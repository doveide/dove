//! Per-worker isolation (`isolated: true`): the worker
//! runs in its own copy of the project, with its own `CARGO_TARGET_DIR`, so
//! a sibling's half-written file never breaks its build. When it is done,
//! its changes merge back into the lead's tree.
//!
//! In a git repository the copy is a worktree of `HEAD` at
//! `agent_dir/worktrees/<session>/<worker>`, with the lead's uncommitted
//! changes (tracked and untracked) copied in and committed there as the
//! base. The worker's diff against that base goes back as a patch
//! (`git apply`; checked once written: applied to the base it must give the
//! worker's tree, or nothing is merged and the copy is kept), falling back
//! to a 3-way merge per file (`git merge-file`)
//! when the lead's tree moved. A conflict leaves the lead's tree untouched
//! and saves the patch beside the worktree (which is kept), unless the lead
//! asked for conflict markers (`merge: "markers"`). With `merge: "review"`
//! (or `isolation.merge: review` in `config.json`) nothing merges on its
//! own: the change waits for the user ([`held_merges`], [`merge_held`],
//! [`discard_held`]). A worker that didn't finish (stopped, failed) merges
//! nothing: its change stays as `<worker>.patch`, for the user to apply
//! ([`saved_changes`], [`apply_saved`]) or for it to go on with when it is
//! resumed.
//!
//! Elsewhere the copy is a plain directory copy (honouring `.gitignore`),
//! and the diff is by file hashes: a file both sides changed conflicts.
//!
//! A kept copy is described by `<worker>.json` beside it, so a later process
//! can merge or discard it. A copy an agent is working in is described the
//! same way by `<worker>.live`: when dove closes or crashes under the agent
//! the copy stays, and the agent goes on in it when it is brought back
//! ([`Isolation::reopen`]).

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

use dove_git::worktree::{self, NO_HOOKS, NO_MAINTENANCE};
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh64::xxh64;

use crate::tools::{
    edit::diff::line_runs,
    util::{canonical_key, is_safe_segment, is_safe_session_id, lexical_normalize, validate_agent_name},
};

/// The worker's `CARGO_TARGET_DIR`, inside its copy (never merged back).
pub(crate) const TARGET_DIR: &str = ".flock-target";

/// Merges into a tree happen one at a time.
static MERGE: Mutex<()> = Mutex::new(());
/// Serializes `git worktree add` on the shared repository metadata when many parallel workers spawn at once.
static WORKTREE_ADD: Mutex<()> = Mutex::new(());

/// How often a git command runs that keeps losing the race for an object,
/// and the wait after the first try (longer after each).
const OBJECT_TRIES: u32 = 6;
const OBJECT_WAIT: Duration = Duration::from_millis(20);

/// Untracked build directories that should never be copied or indexed into isolated worktrees.
fn is_untracked_build_dir(rel: &str) -> bool {
    let first = rel.split('/').next().unwrap_or("");
    matches!(first, TARGET_DIR | "target" | "node_modules" | ".worktrees")
}

/// Stage all changes in `copy` while excluding local build directories without tripping
/// Git's exit-1 error when a `:(exclude)` pathspec is already matched by `.gitignore`.
fn stage_worktree(copy: &Path) -> Result<(), String> {
    let mut owned: Vec<String> = Vec::new();
    for dir in [TARGET_DIR, "target"] {
        if copy.join(dir).exists() && git(copy, &["check-ignore", "-q", dir]).is_err() {
            owned.push(format!(":(exclude){dir}"));
        }
    }
    let mut args: Vec<&str> = vec!["add", "-A", "--", "."];
    for ex in &owned {
        args.push(ex.as_str());
    }
    git(copy, &args)?;
    Ok(())
}

/// What to do with a finished agent's changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeMode {
    /// Merge; on a conflict keep the lead's tree untouched and save the
    /// patch.
    #[default]
    Patch,
    /// Merge anyway, with conflict markers in the conflicting files.
    Markers,
    /// Don't merge: keep the copy and the patch for the user to merge or
    /// discard.
    Review,
}

impl MergeMode {
    /// `patch`, `markers` or `review`.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim() {
            "patch" => Some(Self::Patch),
            "markers" => Some(Self::Markers),
            "review" => Some(Self::Review),
            _ => None,
        }
    }

    /// `patch`, `markers` or `review`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Patch => "patch",
            Self::Markers => "markers",
            Self::Review => "review",
        }
    }
}

/// What isolated agents' changes do when their `task` item doesn't say:
/// `config.json`'s `isolation.merge` (default [`MergeMode::Patch`]).
pub fn default_merge(agent_dir: &Path) -> MergeMode {
    crate::runtime::Settings::load(agent_dir).0.isolation_merge
}

/// Set `agents.isolation_merge` in `settings.jsonc`, keeping everything else;
/// running sessions take it for agents that finish afterwards.
pub fn set_default_merge(agent_dir: &Path, mode: MergeMode) -> anyhow::Result<()> {
    dove_config::agent::save_agent_setting(agent_dir, dove_config::agent::keys::ISOLATION_MERGE, Some(&serde_json::json!(mode.name())))
}

/// Where a worker's copy is, so paths can move between it and the lead's
/// tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PathMap {
    /// The lead's tree (the repository root, or the copied directory).
    pub main: PathBuf,
    /// The same tree as the session spells it, when that isn't `main`
    /// (a Windows short name like `RUNNER~1`, a symlinked folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<PathBuf>,
    /// The worker's copy of it.
    pub copy: PathBuf,
}

impl PathMap {
    /// `path` in the copy, as the same path in the lead's tree; anything
    /// else unchanged.
    pub fn to_main(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(&self.copy) {
            Ok(rest) => self.main.join(rest),
            Err(_) => path.to_path_buf(),
        }
    }

    /// Every mention of the lead's tree in the string values of `args`,
    /// pointed at the copy: a worker that names a project path by its
    /// absolute path still edits its own copy.
    pub fn args_to_copy(&self, args: serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match args {
            Value::String(text) => Value::String(self.text_to_copy(&text)),
            Value::Array(items) => Value::Array(items.into_iter().map(|item| self.args_to_copy(item)).collect()),
            Value::Object(map) => Value::Object(map.into_iter().map(|(key, value)| (key, self.args_to_copy(value))).collect()),
            other => other,
        }
    }

    fn text_to_copy(&self, text: &str) -> String {
        let copy = self.copy.to_string_lossy();
        let mut spellings: Vec<_> = std::iter::once(&self.main).chain(&self.given).map(|main| main.to_string_lossy()).collect();
        // The longer first, so one that contains the other (`/private/var/…`
        // and `/var/…`) is never half replaced.
        spellings.sort_by_key(|main| std::cmp::Reverse(main.len()));
        let mut out = text.to_owned();
        for main in spellings {
            // Both separators, and (Windows) any case of the drive and folders.
            for (from, to) in [(main.replace('/', "\\"), copy.replace('/', "\\")), (main.replace('\\', "/"), copy.replace('\\', "/"))] {
                out = replace_prefixes(&out, &from, &to);
            }
        }
        out
    }
}

/// `text` with every occurrence of `from` that ends at a path boundary
/// replaced by `to` (case-insensitively on case-insensitive volumes).
fn replace_prefixes(text: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        return text.to_owned();
    }
    let from_path = Path::new(from);
    let fold = |s: &str| dove_os::paths::fold_ascii_case_for(from_path, s);
    let (haystack, needle) = (fold(text), fold(from));
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = haystack[at..].find(&needle) {
        let start = at + found;
        let end = start + needle.len();
        let boundary = text[end..].chars().next().is_none_or(|c| matches!(c, '/' | '\\' | '"' | '\'' | ' ' | ':'));
        out.push_str(&text[at..start]);
        out.push_str(if boundary { to } else { &text[start..end] });
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// A worker's copy of the project.
#[derive(Serialize, Deserialize)]
pub(crate) struct Isolation {
    map: PathMap,
    /// The worker's working directory inside its copy.
    cwd: PathBuf,
    /// Where the patch goes when it can't merge.
    patch_path: PathBuf,
    kind: Kind,
    /// The worker's name, for conflict marker labels.
    name: String,
}

#[derive(Serialize, Deserialize)]
enum Kind {
    /// A git worktree; `base` is the commit holding the lead's tree as it
    /// was when the worker started.
    Git { base: String },
    /// A directory copy; the hash of every file as copied.
    Copy { base: BTreeMap<String, u64> },
}

/// One file the worker changed: its path relative to the tree root (with
/// `/`), its content at the base (git) and its content now (`None`:
/// deleted).
struct Change {
    rel: String,
    base: Option<Vec<u8>>,
    base_hash: Option<u64>,
    theirs: Option<Vec<u8>>,
    #[cfg(unix)]
    base_exec: Option<bool>,
    #[cfg(unix)]
    theirs_mode: Option<u32>,
}

/// How a worker's changes went back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Merged {
    /// It changed nothing.
    Nothing,
    /// Applied: the files it changed, relative to `root`.
    Clean { root: PathBuf, files: Vec<String> },
    /// Both sides changed `files`. With `markers` they carry conflict
    /// markers in the lead's tree and the worker's copy is cleaned up;
    /// otherwise the tree is untouched, the whole change is in `patch`,
    /// and the worker's copy stays at `copy`.
    Conflict { root: PathBuf, files: Vec<String>, patch: PathBuf, copy: PathBuf, markers: bool },
    /// The worker didn't finish: nothing was merged; its changes, if any,
    /// are in `patch`.
    Unmerged { patch: Option<PathBuf> },
    /// Kept for the user's review (`merge: "review"`): nothing merged yet.
    Held { root: PathBuf, files: Vec<String>, patch: PathBuf },
    /// The merge itself failed.
    Failed(String),
}

impl Merged {
    /// What the lead reads after the worker's result.
    pub fn report(&self) -> String {
        let list = |root: &Path, files: &[String]| {
            let shown: Vec<&str> = files.iter().map(String::as_str).collect();
            format!("{} (in {})", shown.join(", "), root.display())
        };
        match self {
            Merged::Nothing => "Isolated: it changed no files.".to_owned(),
            Merged::Clean { root, files } => format!("Isolated: merged its changes cleanly into {}.", list(root, files)),
            Merged::Conflict { root, files, markers: true, .. } => {
                format!("Isolated: its changes conflicted with yours. Merged with conflict markers in {}; resolve them.", list(root, files),)
            }
            Merged::Conflict { root, files, patch, copy, markers: false } => format!(
                "Isolated: its changes conflict with yours in {}. Your tree is untouched. Its whole change is the patch \
                 {} (apply it with `git apply --3way`, or merge by hand); its copy of the project stays at {}.",
                list(root, files),
                patch.display(),
                copy.display()
            ),
            Merged::Unmerged { patch: Some(patch) } => {
                format!("Isolated: it didn't finish, so nothing was merged. Its changes are saved as {}.", patch.display())
            }
            Merged::Unmerged { patch: None } => "Isolated: it didn't finish and changed no files.".to_owned(),
            Merged::Held { root, files, patch } => format!(
                "Isolated: its changes to {} wait for the user's review and are not in your tree yet (the patch is {}).",
                list(root, files),
                patch.display()
            ),
            Merged::Failed(error) => format!("Isolated: merging its changes failed: {error}"),
        }
    }
}

/// Canonical merge status for one isolated lane inside an [`OrderedMergeGroup`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LaneMergeStatus {
    /// Worker made no file changes.
    Nothing,
    /// Worker changes merged cleanly into `root`.
    Clean { root: PathBuf, files: Vec<String> },
    /// Worker changes conflicted with earlier lanes or the lead's tree.
    Conflict { root: PathBuf, files: Vec<String>, patch: PathBuf, copy: PathBuf, markers: bool },
    /// Worker changes are held for review (`merge: "review"`).
    Held { root: PathBuf, files: Vec<String>, patch: PathBuf },
    /// Worker did not finish; changes (if any) were saved as a patch.
    Unmerged { patch: Option<PathBuf> },
    /// Merge failed with an error.
    Failed(String),
    /// Lane exited, aborted, failed, or panicked before reaching the merge point.
    Skipped { reason: String },
}

impl LaneMergeStatus {
    pub(crate) fn from_merged(merged: &Merged) -> Self {
        let sorted = |files: &[String]| {
            let mut out = files.to_vec();
            out.sort();
            out.dedup();
            out
        };
        match merged {
            Merged::Nothing => Self::Nothing,
            Merged::Clean { root, files } => Self::Clean { root: root.clone(), files: sorted(files) },
            Merged::Conflict { root, files, patch, copy, markers } => {
                Self::Conflict { root: root.clone(), files: sorted(files), patch: patch.clone(), copy: copy.clone(), markers: *markers }
            }
            Merged::Held { root, files, patch } => Self::Held { root: root.clone(), files: sorted(files), patch: patch.clone() },
            Merged::Unmerged { patch } => Self::Unmerged { patch: patch.clone() },
            Merged::Failed(error) => Self::Failed(error.clone()),
        }
    }

    /// True when this lane did not merge cleanly into the main repository tree
    /// and therefore blocks unsafe downstream mutating/publish steps unless handled.
    pub(crate) fn is_conflict_or_blocking(&self) -> bool {
        matches!(self, Self::Conflict { .. } | Self::Held { .. } | Self::Failed(_) | Self::Unmerged { .. })
    }
}

/// Final merge outcome recorded for one lane in canonical lane order `0..N-1`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LaneMergeOutcome {
    pub lane_index: usize,
    pub worker: String,
    pub status: LaneMergeStatus,
}

/// Coordinates isolated worktree merges for a parallel fan-out so lanes always
/// execute [`Isolation::finish`] in canonical lane order `0, 1, ..., N-1`
/// regardless of wall-clock completion order.
pub(crate) struct OrderedMergeGroup {
    slots: usize,
    inner: Mutex<MergeGroupState>,
    changed: Condvar,
}

struct MergeGroupState {
    next_slot: usize,
    outcomes: Vec<Option<LaneMergeOutcome>>,
}

/// Linear RAII handle for one lane of an [`OrderedMergeGroup`].
///
/// Dropping a ticket without calling [`Self::finish`] or
/// [`Self::finish_with_snapshot`] immediately marks its slot as skipped and
/// wakes subsequent lanes, ensuring panics, aborts, or early failures can
/// never deadlock the ordered merge barrier.
pub(crate) struct LaneMergeTicket {
    group: Arc<OrderedMergeGroup>,
    slot: usize,
    lane_index: usize,
    settled: bool,
}

impl OrderedMergeGroup {
    /// Create a coordinator for `lanes` sequential slots (`0..lanes`) whose
    /// canonical lane indices match `0..lanes`.
    pub(crate) fn new(lanes: usize) -> (Arc<Self>, Vec<LaneMergeTicket>) {
        let indices: Vec<usize> = (0..lanes).collect();
        Self::with_lane_indices(&indices)
    }

    /// Create a coordinator whose barrier slots `0..lane_indices.len()` map to
    /// the given canonical `Parallel` lane indices.
    pub(crate) fn with_lane_indices(lane_indices: &[usize]) -> (Arc<Self>, Vec<LaneMergeTicket>) {
        let slots = lane_indices.len();
        let group = Arc::new(Self {
            slots,
            inner: Mutex::new(MergeGroupState { next_slot: 0, outcomes: vec![None; slots] }),
            changed: Condvar::new(),
        });
        let tickets = lane_indices
            .iter()
            .enumerate()
            .map(|(slot, &lane_index)| LaneMergeTicket { group: group.clone(), slot, lane_index, settled: false })
            .collect();
        (group, tickets)
    }

    fn advance_locked(&self, state: &mut MergeGroupState) {
        while state.next_slot < self.slots && state.outcomes[state.next_slot].is_some() {
            state.next_slot += 1;
        }
    }

    fn wait_turn(&self, slot: usize) {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.advance_locked(&mut state);
        while state.next_slot < slot {
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
            self.advance_locked(&mut state);
        }
    }

    fn complete(&self, slot: usize, outcome: LaneMergeOutcome) {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if slot < self.slots {
            state.outcomes[slot] = Some(outcome);
        }
        self.advance_locked(&mut state);
        self.changed.notify_all();
    }

    /// Mark `slot` skipped if it has not already settled, advancing the barrier
    /// past contiguous settled slots and waking waiting lanes.
    pub(crate) fn skip(&self, slot: usize, lane_index: usize, worker: Option<&str>, reason: impl Into<String>) {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if slot < self.slots && state.outcomes[slot].is_none() {
            state.outcomes[slot] = Some(LaneMergeOutcome {
                lane_index,
                worker: worker.unwrap_or("").to_owned(),
                status: LaneMergeStatus::Skipped { reason: reason.into() },
            });
        }
        self.advance_locked(&mut state);
        self.changed.notify_all();
    }

    /// Recorded outcomes in canonical slot order `0..N-1`.
    #[cfg(test)]
    pub(crate) fn outcomes(&self) -> Vec<LaneMergeOutcome> {
        let state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.outcomes.iter().flatten().cloned().collect()
    }
}

impl LaneMergeTicket {
    /// Explicitly mark this lane skipped without waiting for earlier lanes.
    pub(crate) fn skip(mut self, worker: impl Into<String>, reason: impl Into<String>) {
        self.settled = true;
        self.group.skip(self.slot, self.lane_index, Some(&worker.into()), reason);
    }

    /// Wait for this lane's canonical turn `0 -> 1 -> ... -> N-1`, execute
    /// [`Isolation::finish`], record its [`LaneMergeOutcome`], and release
    /// subsequent lanes.
    #[cfg(test)]
    pub(crate) fn finish(
        self,
        worker: impl Into<String>,
        isolation: Isolation,
        mode: MergeMode,
        finished: bool,
    ) -> (Merged, LaneMergeOutcome) {
        let (merged, outcome, _) = self.finish_with_snapshot(worker, isolation, mode, finished, false, || false);
        (merged, outcome)
    }

    /// Like [`Self::finish`], optionally capturing a pre-merge localization
    /// snapshot once this lane's turn arrives. Re-checks `is_aborted` right
    /// after [`OrderedMergeGroup::wait_turn`] so a run cancelled while queued
    /// behind earlier lanes never merges into the main repository.
    pub(crate) fn finish_with_snapshot(
        mut self,
        worker: impl Into<String>,
        isolation: Isolation,
        mode: MergeMode,
        finished: bool,
        capture_snapshot: bool,
        is_aborted: impl Fn() -> bool,
    ) -> (Merged, LaneMergeOutcome, Option<(BTreeMap<String, Vec<u8>>, BTreeMap<String, Option<Vec<u8>>>)>) {
        let worker = worker.into();
        self.group.wait_turn(self.slot);
        let finished = finished && !is_aborted();
        let snapshot = if finished && capture_snapshot { isolation.snapshot_for_localization() } else { None };
        let merged = isolation.finish(mode, finished);
        let outcome = LaneMergeOutcome { lane_index: self.lane_index, worker, status: LaneMergeStatus::from_merged(&merged) };
        self.group.complete(self.slot, outcome.clone());
        self.settled = true;
        (merged, outcome, snapshot)
    }
}

impl Drop for LaneMergeTicket {
    fn drop(&mut self) {
        if !self.settled {
            self.group.skip(self.slot, self.lane_index, None, "lane exited before merge");
        }
    }
}

/// Verify `copy` resolves to a single safe direct child strictly inside `dir`
/// (and is not a symlink escaping `dir`) before any destructive worktree/directory operation.
fn verify_copy_path(dir: &Path, copy: &Path) -> Result<(), String> {
    let check_direct_child = |base: &Path, target: &Path| -> Result<(), String> {
        let Ok(rel) = target.strip_prefix(base) else {
            return Err(format!("worker copy path {} escapes {}", copy.display(), base.display()));
        };
        let mut components = rel.components();
        let single_safe = matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(part)), None) if part.to_str().is_some_and(is_safe_segment)
        );
        if !single_safe || target.parent() != Some(base) {
            return Err(format!("worker copy path {} is not a direct child of {}", copy.display(), base.display()));
        }
        Ok(())
    };
    let dir_lex = lexical_normalize(dir);
    let copy_lex = lexical_normalize(copy);
    check_direct_child(&dir_lex, &copy_lex)?;

    let base = canonical_key(dir);
    if let Ok(meta) = fs::symlink_metadata(copy)
        && meta.file_type().is_symlink()
    {
        return Err(format!("worker copy path {} is a symlink", copy.display()));
    }
    let copy_canon = canonical_key(copy);
    check_direct_child(&base, &copy_canon)?;
    Ok(())
}

/// Validate `name` and build its direct child path inside `dir`.
fn checked_copy_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    validate_agent_name(name).map_err(|reason| format!("invalid worker name `{}`: {reason}", name.escape_debug()))?;
    let copy = dir.join(name);
    verify_copy_path(dir, &copy)?;
    Ok(copy)
}

/// Append `.ext` to `path` without replacing an existing extension on the file name
/// (unlike `Path::with_extension`, which would collide dotted names like `v1.0` and `v1.1`).
fn append_extension(path: &Path, ext: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".");
    os.push(ext);
    PathBuf::from(os)
}

/// Whether `dir` already holds an active `.live` sidecar (and copy directory)
/// whose worker name matches `name` case-insensitively, protecting live
/// worktrees from destruction on case-insensitive filesystems (APFS/NTFS).
fn active_live_conflict(dir: &Path, name: &str) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("live"))
            && let Some(stem) = path.file_stem().and_then(OsStr::to_str)
            && stem.eq_ignore_ascii_case(name)
            && dir.join(stem).exists()
        {
            return Some(stem.to_owned());
        }
    }
    None
}

impl Isolation {
    /// A copy of the project around `cwd` for `name`, under `dir`
    /// (`agent_dir/worktrees/<session>`).
    pub fn create(cwd: &Path, dir: &Path, name: &str) -> Result<Isolation, String> {
        validate_agent_name(name).map_err(|reason| format!("invalid worker name `{}`: {reason}", name.escape_debug()))?;
        fs::create_dir_all(dir).map_err(|error| format!("can't create {}: {error}", dir.display()))?;
        let given = lexical_normalize(cwd);
        let cwd = canonical_key(cwd);
        let dir = canonical_key(dir);
        let copy = checked_copy_path(&dir, name)?;
        if let Some(existing) = active_live_conflict(&dir, name) {
            return Err(format!("worker `{existing}` already has an active copy in {}", dir.display()));
        }
        let patch_path = dir.join(format!("{name}.patch"));
        let repo = git(&cwd, &["rev-parse", "--show-toplevel"]).ok().map(|top| canonical_key(Path::new(top.trim())));
        let with_head = repo.filter(|root| git(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok());
        let (main, kind) = match with_head {
            Some(root) => {
                let base = create_worktree(&root, &dir, &copy)?;
                (root, Kind::Git { base })
            }
            None => {
                let base = create_copy(&cwd, &dir, &copy)?;
                (cwd.clone(), Kind::Copy { base })
            }
        };
        let inside = cwd.strip_prefix(&main).map(Path::to_path_buf).unwrap_or_default();
        let mut given_main = given;
        for _ in inside.components() {
            given_main.pop();
        }
        let isolation = Isolation {
            cwd: copy.join(inside),
            map: PathMap { given: (given_main != main).then_some(given_main), main, copy },
            patch_path,
            kind,
            name: name.to_owned(),
        };
        isolation.record();
        Ok(isolation)
    }

    /// The copy `name` worked in before, for it to go on in
    /// (`task` + `resume`, `Command::Resume`). The copy it left is taken as
    /// it is: dove closed or crashed under it, or its change is kept for
    /// the user. Without one, a new copy gets the change it had saved
    /// (`<name>.patch`: it failed or was stopped). A copy is never removed
    /// here, and where its earlier work can't be put back it doesn't go on:
    /// the error says where that work is.
    pub fn reopen(cwd: &Path, dir: &Path, name: &str) -> Result<Isolation, String> {
        validate_agent_name(name).map_err(|reason| format!("invalid worker name `{}`: {reason}", name.escape_debug()))?;
        let dir_key = canonical_key(dir);
        let copy = checked_copy_path(&dir_key, name)?;
        let patch = dir_key.join(format!("{name}.patch"));
        for sidecar in [patch.with_extension("live"), patch.with_extension("json")] {
            let Ok(bytes) = fs::read(&sidecar) else { continue };
            match serde_json::from_slice::<Isolation>(&bytes) {
                Ok(isolation)
                    if isolation.map.copy == copy
                        && isolation.patch_path == patch
                        && verify_copy_path(&dir_key, &isolation.map.copy).is_ok()
                        && isolation.map.copy.is_dir() =>
                {
                    // Being worked in again: not a change waiting for the user.
                    isolation.record();
                    let _ = fs::remove_file(patch.with_extension("json"));
                    return Ok(isolation);
                }
                Ok(isolation) if isolation.map.copy != copy || isolation.patch_path != patch => {
                    log::warn!("{} points outside expected worker copy {}", sidecar.display(), copy.display());
                }
                Ok(_) => {}
                Err(error) => log::warn!("{} is unreadable: {error}", sidecar.display()),
            }
        }
        if copy.exists() {
            return Err(format!(
                "its copy of the project at {} has no record of where it started, so it can't go on there. Its edits are in that folder.",
                copy.display()
            ));
        }
        let saved = fs::metadata(&patch).is_ok_and(|file| file.len() > 0);
        let isolation = Self::create(cwd, dir, name)?;
        if saved && let Err(error) = isolation.apply_saved() {
            // The new copy holds nothing of its work; the patch stays.
            isolation.remove();
            return Err(format!(
                "the change it had saved can't be put back in a new copy of the project ({error}). That change is the patch {}.",
                patch.display()
            ));
        }
        Ok(isolation)
    }

    /// Its saved patch, applied to its (new) copy.
    fn apply_saved(&self) -> Result<(), String> {
        match self.kind {
            Kind::Git { .. } => {
                git(&self.map.copy, &["apply", "--binary", "--whitespace=nowarn", &self.patch_path.to_string_lossy()]).map(|_| ())
            }
            // Its patch is against the lead's tree as it was read then, for
            // a person: nothing applies it.
            Kind::Copy { .. } => Err("outside a git repository a saved change isn't applied again".to_owned()),
        }
    }

    /// `<worker>.live` beside the copy while an agent works in it: what
    /// [`Self::reopen`] needs to go on there after dove closed or crashed.
    fn record(&self) {
        let sidecar = self.patch_path.with_extension("live");
        let saved = serde_json::to_vec_pretty(self)
            .map_err(|error| error.to_string())
            .and_then(|json| fs::write(&sidecar, json).map_err(|error| error.to_string()));
        if let Err(error) = saved {
            log::warn!("can't save {}: {error}", sidecar.display());
        }
    }

    /// dove is closing under the agent: its copy stays as it is, with its
    /// record, for it to go on in. What its result says of that.
    pub fn left(self) -> String {
        format!(
            "Isolated: dove closed before it finished, so nothing was merged. Its copy of the project stays at {}; it goes on there when resumed.",
            self.map.copy.display()
        )
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn map(&self) -> Arc<PathMap> {
        Arc::new(self.map.clone())
    }

    /// The environment the worker's commands run with: its own build
    /// directory, and the lead's toolchain when the copy would run another.
    pub fn env(&self) -> Vec<(String, String)> {
        self.env_with(active_toolchain)
    }

    /// [`Self::env`], given the toolchain rustup has `active` in a
    /// directory. A rustup directory override (or a `rust-toolchain` file
    /// above the tree) doesn't reach the copy, so the lead's goes along as
    /// `RUSTUP_TOOLCHAIN`. One the copy runs by itself isn't pinned, so
    /// toolchain files inside the tree keep their say there.
    fn env_with(&self, active: impl Fn(&Path) -> Option<String>) -> Vec<(String, String)> {
        // When `DOVE_SHARED_CARGO_TARGET_DIR` is set (e.g. a warmed shared cache for
        // large Rust/Bevy workspaces), reuse compiled `.rlib`s across isolated worktrees;
        // otherwise default to each worker's own `.flock-target` inside its copy.
        let target_dir = std::env::var("DOVE_SHARED_CARGO_TARGET_DIR")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.map.copy.join(TARGET_DIR).to_string_lossy().into_owned());
        let mut env = vec![("CARGO_TARGET_DIR".to_owned(), target_dir)];
        let lead = active(&self.map.to_main(&self.cwd));
        if let Some(toolchain) = lead.filter(|lead| active(&self.cwd).as_ref() != Some(lead)) {
            env.push(("RUSTUP_TOOLCHAIN".to_owned(), toolchain));
        }
        env
    }

    /// Snapshot the pre-merge base bytes and worker changes (`Some(bytes)` for
    /// created/modified files, `None` for deleted files) before `finish` merges
    /// and removes the worktree, enabling zero-token `p-ddmin` fault localization
    /// if downstream tests fail.
    pub fn snapshot_for_localization(&self) -> Option<(BTreeMap<String, Vec<u8>>, BTreeMap<String, Option<Vec<u8>>>)> {
        let (changes, _) = self.changes().ok()?;
        if changes.is_empty() {
            return None;
        }
        let mut base = BTreeMap::new();
        let mut theirs = BTreeMap::new();
        let is_git = matches!(self.kind, Kind::Git { .. });
        for ch in changes {
            // In Git mode, `ch.base` is already exact (`None` means the worker created a brand-new
            // file, so never read `main` which may contain another parallel worker's just-merged file).
            // In Copy mode, read `main` only when `base_hash` confirms the file existed before.
            let pre_base = if is_git {
                ch.base
            } else if ch.base_hash.is_some() {
                fs::read(self.map.main.join(&ch.rel)).ok()
            } else {
                None
            };
            if let Some(b) = pre_base {
                base.insert(ch.rel.clone(), b);
            }
            theirs.insert(ch.rel, ch.theirs);
        }
        (!theirs.is_empty()).then_some((base, theirs))
    }

    /// Merge the worker's changes back (`finished`), hold them for review,
    /// or save them (it failed), then remove its copy unless a conflict or
    /// a review needs it. Never leaves an orphaned `.live` sidecar behind.
    pub fn finish(self, mode: MergeMode, finished: bool) -> Merged {
        let (changes, patch) = match self.changes() {
            Ok(found) => found,
            Err(error) => {
                // Never leave `.live` orphaned: keep the copy via `.json` if it
                // still exists, or clean up metadata/sidecars if the copy is gone.
                if self.map.copy.is_dir() {
                    if let Err(keep) = self.keep() {
                        log::warn!("can't describe the kept copy of {}: {keep}", self.name);
                        let _ = fs::remove_file(self.patch_path.with_extension("live"));
                    }
                } else {
                    self.remove();
                }
                return Merged::Failed(error);
            }
        };
        if changes.is_empty() {
            self.remove();
            return if finished { Merged::Nothing } else { Merged::Unmerged { patch: None } };
        }
        if let Err(error) = self.save_patch(&patch) {
            // The copy is then the only whole record of the change: kept,
            // for the user to merge or discard.
            if let Err(keep) = self.keep() {
                log::warn!("can't describe the kept copy of {}: {keep}", self.name);
                let _ = fs::remove_file(self.patch_path.with_extension("live"));
            }
            return Merged::Failed(format!("{error}; its copy of the project stays at {}", self.map.copy.display()));
        }
        if !finished {
            self.remove();
            return Merged::Unmerged { patch: Some(self.patch_path.clone()) };
        }
        if mode == MergeMode::Review {
            return match self.keep() {
                Ok(()) => Merged::Held {
                    root: self.map.main.clone(),
                    files: changes.into_iter().map(|change| change.rel).collect(),
                    patch: self.patch_path.clone(),
                },
                Err(error) => {
                    // `save_patch` already verified `<worker>.patch`: drop the copy
                    // and `.live` so `saved_changes()` surfaces the patch cleanly.
                    self.remove();
                    Merged::Failed(error)
                }
            };
        }
        let merged = {
            let _merging = MERGE.lock().unwrap_or_else(PoisonError::into_inner);
            self.merge(&changes, mode)
        };
        match merged {
            Merged::Conflict { markers: false, .. } => {
                if let Err(error) = self.keep() {
                    log::warn!("can't describe the kept copy of {}: {error}; falling back to saved patch", self.name);
                    self.remove();
                }
            }
            Merged::Conflict { markers: true, .. } => {
                // Conflict markers are already written into the lead's tree:
                // clean up the copy, `.live`, `.json`, and `.patch` so neither
                // `held_merges()` nor `saved_changes()` double-applies on top of markers.
                let _ = fs::remove_file(&self.patch_path);
                self.remove();
            }
            Merged::Failed(_) => {
                // Preserve the failed merge via `<worker>.json` so `held_merges()`
                // surfaces it (removing `.live`); if `.json` cannot be written,
                // fall back to `self.remove()` so `saved_changes()` surfaces the
                // verified `<worker>.patch` without an orphaned `.live`.
                if let Err(error) = self.keep() {
                    log::warn!("can't describe the kept copy of {}: {error}; falling back to saved patch", self.name);
                    self.remove();
                }
            }
            _ => {
                let _ = fs::remove_file(&self.patch_path);
                self.remove();
            }
        }
        merged
    }

    /// `<worker>.json` beside the kept copy: what a later merge needs.
    fn keep(&self) -> Result<(), String> {
        let sidecar = self.patch_path.with_extension("json");
        let json = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        fs::write(&sidecar, json).map_err(|error| format!("can't save {}: {error}", sidecar.display()))?;
        let _ = fs::remove_file(self.patch_path.with_extension("live"));
        Ok(())
    }

    /// Write `patch`, the whole change, to the patch file and make sure the
    /// file is all of it: read back it is the same bytes, and in a git copy,
    /// applied to the base it gives exactly the tree the worker left. A
    /// patch that falls short never stands in for the change.
    fn save_patch(&self, patch: &[u8]) -> Result<(), String> {
        let path = &self.patch_path;
        fs::write(path, patch).map_err(|error| format!("can't save {}: {error}", path.display()))?;
        let written = fs::read(path).map_err(|error| format!("can't read back {}: {error}", path.display()))?;
        if written != patch {
            return Err(format!("{} holds {} bytes, not the change's {}", path.display(), written.len(), patch.len()));
        }
        if let Kind::Git { base } = &self.kind {
            self.check_patch(base).map_err(|error| format!("{} is not the whole change: {error}", path.display()))?;
        }
        Ok(())
    }

    /// The patch file, applied to `base` in a scratch index, gives the
    /// tree staged in the copy (by [`Self::changes`]).
    fn check_patch(&self, base: &str) -> Result<(), String> {
        let copy = &self.map.copy;
        let index = self.patch_path.with_extension("index");
        let scratch = [("GIT_INDEX_FILE", index.as_os_str())];
        let patch = self.patch_path.to_string_lossy();
        let rebuilt = git_env(copy, &scratch, &["read-tree", base])
            .and_then(|_| git_env(copy, &scratch, &["apply", "--cached", "--binary", "--whitespace=nowarn", &patch]))
            .and_then(|_| git_env(copy, &scratch, &["write-tree"]));
        let _ = fs::remove_file(&index);
        let rebuilt = String::from_utf8_lossy(&rebuilt?).trim().to_owned();
        let staged = git(copy, &["write-tree"])?.trim().to_owned();
        if rebuilt == staged { Ok(()) } else { Err(format!("applied to the base it gives tree {rebuilt}, the copy has {staged}")) }
    }

    /// The files the worker changed, and the patch of the change.
    fn changes(&self) -> Result<(Vec<Change>, Vec<u8>), String> {
        let copy = &self.map.copy;
        match &self.kind {
            Kind::Git { base } => {
                stage_worktree(copy)?;
                let names = git_bytes(copy, &["diff", "--cached", "--name-only", "--no-renames", "-z", base])?;
                let patch = git_bytes(copy, &["diff", "--cached", "--binary", "--no-renames", base])?;
                let changes = split_z(&names)
                    .into_iter()
                    .map(|rel| {
                        #[cfg(unix)]
                        let base_exec = git(copy, &["ls-tree", base, "--", &rel])
                            .ok()
                            .and_then(|line| line.split_whitespace().next().map(|mode| mode == "100755"));
                        #[cfg(unix)]
                        let theirs_mode = unix_file_mode(&copy.join(&rel));
                        Change {
                            base: git_bytes(copy, &["cat-file", "--filters", &format!("{base}:{rel}")]).ok(),
                            base_hash: None,
                            theirs: fs::read(copy.join(&rel)).ok(),
                            #[cfg(unix)]
                            base_exec,
                            #[cfg(unix)]
                            theirs_mode,
                            rel,
                        }
                    })
                    .collect();
                Ok((changes, patch))
            }
            Kind::Copy { base } => {
                let now = hash_tree(copy)?;
                let paths: BTreeSet<&String> = base.keys().chain(now.keys()).collect();
                let mut changes = Vec::new();
                let mut patch = String::new();
                for rel in paths {
                    if base.get(rel) == now.get(rel) {
                        continue;
                    }
                    let theirs = fs::read(copy.join(rel)).ok();
                    let ours = fs::read(self.map.main.join(rel)).ok();
                    patch.push_str(&unified_diff(rel, ours.as_deref(), theirs.as_deref()));
                    changes.push(Change {
                        rel: rel.clone(),
                        base: None,
                        base_hash: base.get(rel).copied(),
                        theirs,
                        #[cfg(unix)]
                        base_exec: None,
                        #[cfg(unix)]
                        theirs_mode: unix_file_mode(&copy.join(rel)),
                    });
                }
                Ok((changes, patch.into_bytes()))
            }
        }
    }

    /// What merging `changes` would do: apply the patch as is, or write
    /// these files (3-way merged), with these conflicting.
    fn plan(&self, changes: &[Change]) -> Plan {
        let root = &self.map.main;
        // The plain patch first: the lead's tree hasn't moved under it.
        if let Kind::Git { .. } = self.kind
            && git(root, &["apply", "--check", "--binary", &self.patch_path.to_string_lossy()]).is_ok()
        {
            return Plan { apply_patch: true, writes: Vec::new(), conflicts: Vec::new() };
        }
        let mut writes = Vec::new();
        let mut conflicts = Vec::new();
        for change in changes {
            let ours_path = root.join(&change.rel);
            let ours = fs::read(&ours_path).ok();
            match self.resolve(change, ours) {
                Resolution::Keep =>
                {
                    #[cfg(unix)]
                    if let Some(mode) = unix_mode_only_change(&ours_path, change) {
                        writes.push(WriteOp { rel: change.rel.clone(), action: WriteAction::Chmod(mode) });
                    }
                }
                Resolution::Take(Some(content)) => writes.push(WriteOp {
                    rel: change.rel.clone(),
                    action: WriteAction::Write {
                        content,
                        #[cfg(unix)]
                        mode: merged_unix_mode(&ours_path, change),
                    },
                }),
                Resolution::Take(None) => writes.push(WriteOp { rel: change.rel.clone(), action: WriteAction::Remove }),
                Resolution::Conflict(marked) => {
                    conflicts.push(change.rel.clone());
                    if let Some(marked) = marked {
                        writes.push(WriteOp {
                            rel: change.rel.clone(),
                            action: WriteAction::Write {
                                content: marked,
                                #[cfg(unix)]
                                mode: merged_unix_mode(&ours_path, change),
                            },
                        });
                    }
                }
            }
        }
        Plan { apply_patch: false, writes, conflicts }
    }

    fn merge(&self, changes: &[Change], mode: MergeMode) -> Merged {
        let root = self.map.main.clone();
        let files: Vec<String> = changes.iter().map(|change| change.rel.clone()).collect();
        let plan = self.plan(changes);
        if plan.apply_patch {
            return match git(&root, &["apply", "--binary", &self.patch_path.to_string_lossy()]) {
                Ok(_) => Merged::Clean { root, files },
                Err(error) => Merged::Failed(error),
            };
        }
        if !plan.conflicts.is_empty() && mode != MergeMode::Markers {
            return Merged::Conflict {
                root,
                files: plan.conflicts,
                patch: self.patch_path.clone(),
                copy: self.map.copy.clone(),
                markers: false,
            };
        }
        for op in plan.writes {
            let path = root.join(op.rel);
            let written = match op.action {
                WriteAction::Write {
                    content,
                    #[cfg(unix)]
                    mode,
                } => path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| {
                    #[cfg(unix)]
                    {
                        let existing = unix_file_mode(&path);
                        fs::write(&path, content)?;
                        if let Some(target_mode) = mode.or(existing) {
                            use std::os::unix::fs::PermissionsExt as _;
                            fs::set_permissions(&path, fs::Permissions::from_mode(target_mode & 0o7777))?;
                        }
                        Ok(())
                    }
                    #[cfg(not(unix))]
                    {
                        fs::write(&path, content)
                    }
                }),
                WriteAction::Remove => fs::remove_file(&path).or_else(|error| if path.exists() { Err(error) } else { Ok(()) }),
                #[cfg(unix)]
                WriteAction::Chmod(target_mode) => {
                    use std::os::unix::fs::PermissionsExt as _;
                    fs::set_permissions(&path, fs::Permissions::from_mode(target_mode & 0o7777))
                }
            };
            if let Err(error) = written {
                return Merged::Failed(format!("can't write {}: {error}", path.display()));
            }
        }
        if plan.conflicts.is_empty() {
            Merged::Clean { root, files }
        } else {
            Merged::Conflict { root, files: plan.conflicts, patch: self.patch_path.clone(), copy: self.map.copy.clone(), markers: true }
        }
    }

    /// One file: take the worker's version, keep the lead's, or conflict
    /// (with the marked-up text when there is one).
    fn resolve(&self, change: &Change, ours: Option<Vec<u8>>) -> Resolution {
        let theirs = change.theirs.as_deref();
        if ours.as_deref() == theirs {
            return Resolution::Keep;
        }
        let ours_unchanged = match &self.kind {
            Kind::Git { .. } => ours.as_deref() == change.base.as_deref(),
            Kind::Copy { .. } => ours.as_deref().map(|ours| xxh64(ours, 0)) == change.base_hash,
        };
        if ours_unchanged {
            return Resolution::Take(change.theirs.clone());
        }
        let (Some(ours), Some(theirs)) = (ours.as_deref(), theirs) else {
            // Changed on one side, deleted on the other.
            return Resolution::Conflict(None);
        };
        if is_binary(ours) || is_binary(theirs) {
            return Resolution::Conflict(None);
        }
        match (&self.kind, change.base.as_deref()) {
            (Kind::Git { .. }, base) => merge_file(ours, base.unwrap_or_default(), theirs, &self.name, &self.map.copy),
            (Kind::Copy { .. }, _) => Resolution::Conflict(Some(two_way_markers(ours, theirs, &self.name))),
        }
    }

    /// Remove the worker's copy, and its description.
    fn remove(&self) {
        let safe = self.patch_path.parent().is_some_and(|dir| verify_copy_path(dir, &self.map.copy).is_ok());
        if !safe {
            log::warn!("refusing to remove worker copy outside its session directory: {}", self.map.copy.display());
            return;
        }
        if let Kind::Git { .. } = self.kind {
            // The build output is most of the copy: gone before the turn at git.
            let _ = fs::remove_dir_all(self.map.copy.join(TARGET_DIR));
            worktree::remove(&self.map.main, &self.map.copy);
        }
        if self.map.copy.exists()
            && let Err(error) = fs::remove_dir_all(&self.map.copy)
        {
            log::warn!("can't remove the worker copy {}: {error}", self.map.copy.display());
        }
        let _ = fs::remove_file(self.patch_path.with_extension("json"));
        let _ = fs::remove_file(self.patch_path.with_extension("live"));
    }
}

/// What a merge would do (see [`Isolation::plan`]).
struct Plan {
    /// `git apply` takes the patch as it is.
    apply_patch: bool,
    /// Otherwise: each file's merged write/delete/chmod action.
    writes: Vec<WriteOp>,
    conflicts: Vec<String>,
}

struct WriteOp {
    rel: String,
    action: WriteAction,
}

enum WriteAction {
    Write {
        content: Vec<u8>,
        #[cfg(unix)]
        mode: Option<u32>,
    },
    Remove,
    #[cfg(unix)]
    Chmod(u32),
}

#[cfg(unix)]
fn unix_file_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::symlink_metadata(path).ok().filter(|meta| meta.file_type().is_file()).map(|meta| meta.permissions().mode())
}

#[cfg(unix)]
fn merged_unix_mode(ours_path: &Path, change: &Change) -> Option<u32> {
    let theirs_mode = change.theirs_mode?;
    let ours_mode = unix_file_mode(ours_path);
    let theirs_exec = theirs_mode & 0o111 != 0;
    match ours_mode {
        None => Some(theirs_mode),
        Some(om) => {
            if let Some(base_exec) = change.base_exec {
                if theirs_exec != base_exec { Some(theirs_mode) } else { Some(om) }
            } else if theirs_exec {
                Some(theirs_mode)
            } else {
                Some(om)
            }
        }
    }
}

#[cfg(unix)]
fn unix_mode_only_change(ours_path: &Path, change: &Change) -> Option<u32> {
    let theirs_mode = change.theirs_mode?;
    let ours_mode = unix_file_mode(ours_path)?;
    let base_exec = change.base_exec?;
    let theirs_exec = theirs_mode & 0o111 != 0;
    let ours_exec = ours_mode & 0o111 != 0;
    (theirs_exec != base_exec && theirs_exec != ours_exec).then_some(theirs_mode)
}

/// An isolated agent's finished change, kept for the user: held for review
/// (`merge: "review"`), or kept because it conflicted.
#[derive(Clone, Debug, PartialEq)]
pub struct HeldMerge {
    /// The agent's name.
    pub worker: String,
    /// The tree it merges into.
    pub root: PathBuf,
    /// Its whole change (refreshed when listed).
    pub patch: PathBuf,
    /// Its copy of the project.
    pub copy: PathBuf,
    /// The files it changes, relative to `root`, with `/`.
    pub files: Vec<String>,
    /// Lines added and removed.
    pub added: usize,
    pub removed: usize,
    /// It would merge into the tree as it is now without a conflict.
    pub clean: bool,
}

/// Where `session`'s isolated copies are.
fn session_dir(agent_dir: &Path, session: &str) -> Result<PathBuf, String> {
    if !is_safe_session_id(session) {
        return Err(format!("invalid session id `{}`", session.escape_debug()));
    }
    Ok(agent_dir.join("worktrees").join(session))
}

/// The kept copy of `worker` in `session`.
fn load_held(agent_dir: &Path, session: &str, worker: &str) -> Result<Isolation, String> {
    validate_agent_name(worker).map_err(|reason| format!("invalid worker name `{}`: {reason}", worker.escape_debug()))?;
    let dir = canonical_key(&session_dir(agent_dir, session)?);
    let copy = checked_copy_path(&dir, worker)?;
    let patch = dir.join(format!("{worker}.patch"));
    let sidecar = dir.join(format!("{worker}.json"));
    let text = fs::read(&sidecar).map_err(|_| format!("No held change from {worker} in this session."))?;
    let isolation: Isolation = serde_json::from_slice(&text).map_err(|error| format!("{} is unreadable: {error}", sidecar.display()))?;
    if isolation.map.copy != copy || isolation.patch_path != patch {
        return Err(format!("{} refers to a path outside {}", sidecar.display(), dir.display()));
    }
    verify_copy_path(&dir, &isolation.map.copy)?;
    Ok(isolation)
}

/// Every change of `session` kept for the user, by agent name, with what
/// it touches and whether it would merge cleanly now. Blocking (git).
pub fn held_merges(agent_dir: &Path, session: &str) -> Vec<HeldMerge> {
    let Ok(dir) = session_dir(agent_dir, session) else { return Vec::new() };
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut sidecars: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    sidecars.sort();
    let mut held = Vec::new();
    for sidecar in sidecars {
        let Some(worker) = sidecar.file_stem().map(|stem| stem.to_string_lossy().into_owned()) else { continue };
        let isolation = match load_held(agent_dir, session, &worker) {
            Ok(isolation) if isolation.map.copy.is_dir() => isolation,
            Ok(_) => continue,
            Err(error) => {
                log::warn!("{error}");
                continue;
            }
        };
        let (changes, patch) = match isolation.changes() {
            Ok(found) => found,
            Err(error) => {
                log::warn!("reading {worker}'s held change: {error}");
                continue;
            }
        };
        if changes.is_empty() {
            continue;
        }
        if let Err(error) = isolation.save_patch(&patch) {
            log::warn!("can't refresh {worker}'s patch: {error}");
        }
        let text = String::from_utf8_lossy(&patch);
        let count = |sign: char, header: &str| text.lines().filter(|line| line.starts_with(sign) && !line.starts_with(header)).count();
        held.push(HeldMerge {
            clean: isolation.plan(&changes).conflicts.is_empty(),
            added: count('+', "+++"),
            removed: count('-', "---"),
            files: changes.into_iter().map(|change| change.rel).collect(),
            worker,
            root: isolation.map.main.clone(),
            patch: isolation.patch_path.clone(),
            copy: isolation.map.copy.clone(),
        });
    }
    held
}

/// Merge `worker`'s kept change into the tree, then remove its copy and
/// patch: the files it changed. A conflict leaves everything as it is and
/// says where. Blocking (git).
pub fn merge_held(agent_dir: &Path, session: &str, worker: &str) -> Result<Vec<String>, String> {
    let isolation = load_held(agent_dir, session, worker)?;
    let (changes, patch) = isolation.changes()?;
    let merged = if changes.is_empty() {
        Merged::Nothing
    } else {
        isolation.save_patch(&patch)?;
        let _merging = MERGE.lock().unwrap_or_else(PoisonError::into_inner);
        isolation.merge(&changes, MergeMode::Patch)
    };
    match merged {
        Merged::Clean { files, .. } => {
            let _ = fs::remove_file(&isolation.patch_path);
            isolation.remove();
            Ok(files)
        }
        Merged::Nothing => {
            let _ = fs::remove_file(&isolation.patch_path);
            isolation.remove();
            Ok(Vec::new())
        }
        Merged::Conflict { files, patch, .. } => Err(format!(
            "{worker}'s change conflicts with the tree in {}; nothing was merged (the patch is {}).",
            files.join(", "),
            patch.display()
        )),
        Merged::Failed(error) => Err(error),
        other => Err(other.report()),
    }
}

/// Drop `worker`'s kept change: remove its copy and patch. Blocking (git).
pub fn discard_held(agent_dir: &Path, session: &str, worker: &str) -> Result<(), String> {
    let isolation = load_held(agent_dir, session, worker)?;
    isolation.remove();
    let _ = fs::remove_file(&isolation.patch_path);
    Ok(())
}

/// An isolated agent that didn't finish (stopped, failed): its unfinished
/// change saved as a patch, its copy of the project gone.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedChange {
    /// The agent's name.
    pub worker: String,
    /// `<worker>.patch`.
    pub patch: PathBuf,
    /// The files it changes, relative to the repository's root, with `/`.
    pub files: Vec<String>,
}

/// Every unfinished change of `session` saved as a patch, by agent name: a
/// patch with no copy beside it (a kept copy is a [`HeldMerge`], one being
/// worked in has its `.live` record). Blocking (file system).
pub fn saved_changes(agent_dir: &Path, session: &str) -> Vec<SavedChange> {
    let Ok(dir) = session_dir(agent_dir, session) else { return Vec::new() };
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut patches: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "patch"))
        .filter(|patch| {
            !patch.with_extension("").exists() && !patch.with_extension("json").exists() && !patch.with_extension("live").exists()
        })
        .collect();
    patches.sort();
    patches
        .into_iter()
        .filter_map(|patch| {
            let worker = patch.file_stem()?.to_string_lossy().into_owned();
            validate_agent_name(&worker).ok()?;
            let text = fs::read_to_string(&patch).ok().filter(|text| !text.trim().is_empty())?;
            Some(SavedChange { files: patch_files(&text), worker, patch })
        })
        .collect()
}

/// The files a patch changes, from its `diff --git a/<file> b/<file>`
/// headers (`diff --flock` outside git).
fn patch_files(text: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let headers = text.lines().filter_map(|line| line.strip_prefix("diff --git ").or_else(|| line.strip_prefix("diff --flock ")));
    for file in headers.filter_map(|header| header.split_once(" b/").map(|(_, file)| file)) {
        if !files.iter().any(|seen| seen == file) {
            files.push(file.to_owned());
        }
    }
    files
}

/// Put `worker`'s saved change into the repository around `cwd` (three-way
/// where the tree moved since), then remove the patch: the files it
/// changed. A patch that doesn't apply stays, and the error says where it
/// is. Blocking (git).
pub fn apply_saved(agent_dir: &Path, session: &str, worker: &str, cwd: &Path) -> Result<Vec<String>, String> {
    validate_agent_name(worker).map_err(|reason| format!("invalid worker name `{}`: {reason}", worker.escape_debug()))?;
    let patch = session_dir(agent_dir, session)?.join(format!("{worker}.patch"));
    let text = fs::read_to_string(&patch).map_err(|_| format!("No saved change from {worker} in this session."))?;
    let root = git(cwd, &["rev-parse", "--show-toplevel"])
        .map(|top| PathBuf::from(top.trim()))
        .map_err(|_| format!("{} is not in a git repository, so the patch {} can't be applied there.", cwd.display(), patch.display()))?;
    git(&root, &["apply", "--3way", "--binary", "--whitespace=nowarn", &patch.to_string_lossy()])
        .map_err(|error| format!("{worker}'s change doesn't apply to the tree ({}); it stays in {}.", error.trim(), patch.display()))?;
    let _ = fs::remove_file(&patch);
    Ok(patch_files(&text))
}

enum Resolution {
    Keep,
    /// The worker's version (`None`: delete the file).
    Take(Option<Vec<u8>>),
    Conflict(Option<Vec<u8>>),
}

/// Copy one uncommitted entry from `root` into `copy`, preserving symlinks on
/// Unix and handling broken symlinks cleanly without crashing or deleting.
fn copy_worktree_entry(from: &Path, to: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(from) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Ok(to_meta) = fs::symlink_metadata(to)
                && !to_meta.file_type().is_dir()
            {
                let _ = fs::remove_file(to);
            }
            return Ok(());
        }
        Err(error) => return Err(format!("can't inspect {}: {error}", from.display())),
    };
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            let target = fs::read_link(from).map_err(|error| format!("can't read symlink {}: {error}", from.display()))?;
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|error| format!("can't create {}: {error}", parent.display()))?;
            }
            if let Ok(to_meta) = fs::symlink_metadata(to) {
                if to_meta.file_type().is_dir() {
                    let _ = fs::remove_dir_all(to);
                } else {
                    let _ = fs::remove_file(to);
                }
            }
            std::os::unix::fs::symlink(&target, to).map_err(|error| format!("can't symlink {}: {error}", to.display()))?;
            return Ok(());
        }
        #[cfg(not(unix))]
        {
            // On non-Unix platforms, only dereference valid symlinks pointing to regular
            // files; skip broken or directory symlinks cleanly without crashing or deleting.
            if !from.is_file() {
                return Ok(());
            }
        }
    } else if !meta.file_type().is_file() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("can't create {}: {error}", parent.display()))?;
    }
    // Replace an existing symlink at `to` rather than writing through it.
    if fs::symlink_metadata(to).is_ok_and(|to_meta| to_meta.file_type().is_symlink()) {
        let _ = fs::remove_file(to);
    }
    fs::copy(from, to).map_err(|error| format!("can't copy {}: {error}", from.display()))?;
    Ok(())
}

/// A worktree of `root`'s `HEAD` at `copy`, with the lead's uncommitted
/// changes committed on top; returns that commit.
fn create_worktree(root: &Path, worktrees_dir: &Path, copy: &Path) -> Result<String, String> {
    verify_copy_path(worktrees_dir, copy)?;
    {
        let _guard = WORKTREE_ADD.lock().unwrap_or_else(PoisonError::into_inner);
        verify_copy_path(worktrees_dir, copy)?;
        if copy.exists() {
            worktree::remove(root, copy);
        }
        worktree::add_detached(root, copy, "HEAD", false).map_err(|error| format!("{error:#}"))?;
    }
    git(copy, &[NO_HOOKS[0], NO_HOOKS[1], "reset", "--hard", "-q"])?;
    // Serialize the uncommitted snapshot/copy from `root` against concurrently
    // finishing isolated workers merging back into `root`. `WORKTREE_ADD` is
    // already released above, so lock ordering cannot deadlock.
    {
        let _merging = MERGE.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = git_bytes(root, &["diff", "HEAD", "--name-only", "--no-renames", "-z"])?;
        let untracked = git_bytes(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        for rel in split_z(&changed).into_iter().chain(split_z(&untracked).into_iter().filter(|r| !is_untracked_build_dir(r))) {
            let (from, to) = (root.join(&rel), copy.join(&rel));
            copy_worktree_entry(&from, &to)?;
        }
    }
    stage_worktree(copy)?;
    let identity = ["-c", "user.name=Flock", "-c", "user.email=flock@dove.invalid", "-c", "commit.gpgsign=false"];
    let mut commit: Vec<&str> = NO_HOOKS.to_vec();
    commit.extend(identity);
    commit.extend(NO_MAINTENANCE);
    commit.extend(["commit", "-q", "--no-verify", "--allow-empty", "-m", "Flock: the lead's tree"]);
    git(copy, &commit)?;
    git(copy, &["rev-parse", "HEAD"]).map(|base| base.trim().to_owned())
}

/// Copy `root` (what `.gitignore` keeps) to `copy`; returns the hashes.
fn create_copy(root: &Path, worktrees_dir: &Path, copy: &Path) -> Result<BTreeMap<String, u64>, String> {
    verify_copy_path(worktrees_dir, copy)?;
    if copy.exists() {
        fs::remove_dir_all(copy).map_err(|error| format!("can't clear {}: {error}", copy.display()))?;
    }
    fs::create_dir_all(copy).map_err(|error| format!("can't create {}: {error}", copy.display()))?;
    let mut base = BTreeMap::new();
    let _merging = MERGE.lock().unwrap_or_else(PoisonError::into_inner);
    for (rel, path) in tree_files(root, Some(copy)) {
        let bytes = fs::read(&path).map_err(|error| format!("can't read {}: {error}", path.display()))?;
        let to = copy.join(&rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("can't create {}: {error}", parent.display()))?;
        }
        fs::write(&to, &bytes).map_err(|error| format!("can't copy {}: {error}", path.display()))?;
        #[cfg(unix)]
        if let Some(mode) = unix_file_mode(&path) {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(&to, fs::Permissions::from_mode(mode & 0o7777));
        }
        base.insert(rel, xxh64(&bytes, 0));
    }
    Ok(base)
}

/// The hash of every file under `root` (what `.gitignore` keeps).
fn hash_tree(root: &Path) -> Result<BTreeMap<String, u64>, String> {
    tree_files(root, None)
        .into_iter()
        .map(|(rel, path)| {
            let bytes = fs::read(&path).map_err(|error| format!("can't read {}: {error}", path.display()))?;
            Ok((rel, xxh64(&bytes, 0)))
        })
        .collect()
}

/// Files under `root` by `/`-separated relative path: `.gitignore`d
/// files, `.git`, the build directory and `skip` left out.
fn tree_files(root: &Path, skip: Option<&Path>) -> Vec<(String, PathBuf)> {
    let skip = skip.map(Path::to_path_buf);
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(move |entry| {
            let name = entry.file_name();
            name != ".git" && name != TARGET_DIR && skip.as_deref().is_none_or(|skip| !entry.path().starts_with(skip))
        })
        .build();
    walker
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let rel = entry.path().strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            Some((rel, entry.into_path()))
        })
        .collect()
}

/// `git merge-file` of the three versions: the merge, or a conflict with
/// markers.
fn merge_file(ours: &[u8], base: &[u8], theirs: &[u8], name: &str, scratch: &Path) -> Resolution {
    if !is_safe_segment(name) {
        return Resolution::Conflict(None);
    }
    let dir = append_extension(scratch, "merge");
    if dir.parent() != scratch.parent() || fs::create_dir_all(&dir).is_err() {
        return Resolution::Conflict(None);
    }
    let files = [("ours", ours), ("base", base), ("theirs", theirs)].map(|(file, bytes)| {
        let path = dir.join(file);
        fs::write(&path, bytes).map(|()| path)
    });
    let [Ok(ours_path), Ok(base_path), Ok(theirs_path)] = files else {
        let _ = fs::remove_dir_all(&dir);
        return Resolution::Conflict(None);
    };
    let output = command("git")
        .args(["merge-file", "-p", "-L", "lead", "-L", "base", "-L", name])
        .arg(&ours_path)
        .arg(&base_path)
        .arg(&theirs_path)
        .stdin(Stdio::null())
        .output();
    let _ = fs::remove_dir_all(&dir);
    match output {
        Ok(output) => match output.status.code() {
            Some(0) => Resolution::Take(Some(output.stdout)),
            Some(code) if code > 0 && code < 128 => Resolution::Conflict(Some(output.stdout)),
            _ => Resolution::Conflict(None),
        },
        Err(_) => Resolution::Conflict(None),
    }
}

/// Without a base: the two versions between markers.
fn two_way_markers(ours: &[u8], theirs: &[u8], name: &str) -> Vec<u8> {
    let block = |out: &mut Vec<u8>, side: &[u8]| {
        out.extend_from_slice(side);
        if !side.is_empty() && !side.ends_with(b"\n") {
            out.push(b'\n');
        }
    };
    let mut out = b"<<<<<<< lead\n".to_vec();
    block(&mut out, ours);
    out.extend_from_slice(b"=======\n");
    block(&mut out, theirs);
    let _ = writeln!(out, ">>>>>>> {name}");
    out
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8000).any(|&byte| byte == 0) || std::str::from_utf8(bytes).is_err()
}

/// A unified diff of `rel` from `old` to `new` (`None`: absent), three lines
/// of context.
fn unified_diff(rel: &str, old: Option<&[u8]>, new: Option<&[u8]>) -> String {
    const CONTEXT: usize = 3;
    let (from, to) = (
        if old.is_some() { format!("a/{rel}") } else { "/dev/null".to_owned() },
        if new.is_some() { format!("b/{rel}") } else { "/dev/null".to_owned() },
    );
    let mut out = format!("diff --flock a/{rel} b/{rel}\n");
    let (old_bytes, new_bytes) = (old.unwrap_or_default(), new.unwrap_or_default());
    if is_binary(old_bytes) || is_binary(new_bytes) {
        out.push_str(&format!("Binary files {from} and {to} differ\n"));
        return out;
    }
    let (old_text, new_text) = (String::from_utf8_lossy(old_bytes), String::from_utf8_lossy(new_bytes));
    let lines = |text: &str| -> Vec<String> {
        if text.is_empty() { Vec::new() } else { text.strip_suffix('\n').unwrap_or(text).split('\n').map(str::to_owned).collect() }
    };
    let (a, b) = (lines(&old_text), lines(&new_text));
    out.push_str(&format!("--- {from}\n+++ {to}\n"));
    // Every row: (kind, line); then hunks around the changes.
    let mut rows: Vec<(char, &str)> = Vec::new();
    if a.is_empty() || b.is_empty() {
        rows.extend(a.iter().map(|line| ('-', line.as_str())));
        rows.extend(b.iter().map(|line| ('+', line.as_str())));
    } else {
        let (mut i, mut j) = (0usize, 0usize);
        for run in line_runs(&a.join("\n"), &b.join("\n")) {
            for _ in 0..run.count {
                if run.removed {
                    rows.push(('-', a.get(i).map_or("", String::as_str)));
                    i += 1;
                } else if run.added {
                    rows.push(('+', b.get(j).map_or("", String::as_str)));
                    j += 1;
                } else {
                    rows.push((' ', a.get(i).map_or("", String::as_str)));
                    i += 1;
                    j += 1;
                }
            }
        }
    }
    let changed: Vec<usize> = rows.iter().enumerate().filter(|(_, (kind, _))| *kind != ' ').map(|(at, _)| at).collect();
    let mut at = 0;
    while at < changed.len() {
        let start = changed[at].saturating_sub(CONTEXT);
        let mut end = changed[at];
        while at < changed.len() && changed[at] <= end + 2 * CONTEXT {
            end = changed[at];
            at += 1;
        }
        let end = (end + CONTEXT + 1).min(rows.len());
        let before = |kind: char| rows[..start].iter().filter(|(k, _)| *k == ' ' || *k == kind).count();
        let count = |kind: char| rows[start..end].iter().filter(|(k, _)| *k == ' ' || *k == kind).count();
        let (old_count, new_count) = (count('-'), count('+'));
        let old_start = if old_count == 0 { before('-') } else { before('-') + 1 };
        let new_start = if new_count == 0 { before('+') } else { before('+') + 1 };
        out.push_str(&format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"));
        for (kind, line) in &rows[start..end] {
            out.push(*kind);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn split_z(bytes: &[u8]) -> Vec<String> {
    bytes.split(|&byte| byte == 0).filter(|part| !part.is_empty()).map(|part| String::from_utf8_lossy(part).into_owned()).collect()
}

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    dove_os::spawn::quiet(&mut command);
    command
}

/// `git -C dir <args>`'s output, without a console window.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_bytes(dir, args).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_env(dir, &[], args)
}

/// [`git_bytes`] with `env` set for git.
pub(crate) fn git_env(dir: &Path, env: &[(&str, &OsStr)], args: &[&str]) -> Result<Vec<u8>, String> {
    again_after_object_race(|| run_git(dir, env, args))
}

/// The copies share one object store. Two agents that store the same content
/// at the same moment write the same object, and Windows refuses one of
/// them: `run` runs again then, and finds the object there.
fn again_after_object_race(mut run: impl FnMut() -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    let mut tries = 1;
    loop {
        match run() {
            Err(error) if tries < OBJECT_TRIES && lost_object_race(&error) => {
                log::debug!("flock: {error}; trying again");
                std::thread::sleep(OBJECT_WAIT * tries);
                tries += 1;
            }
            done => return done,
        }
    }
}

/// `error: unable to write file …/.git/objects/c5/…: Permission denied`.
fn lost_object_race(error: &str) -> bool {
    error.lines().any(|line| line.contains("unable to write file") && line.contains("/objects/") && line.contains("Permission denied"))
}

fn run_git(dir: &Path, env: &[(&str, &OsStr)], args: &[&str]) -> Result<Vec<u8>, String> {
    let output = command("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.longpaths=true"])
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("can't run git: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// The toolchain rustup has active in `dir` (`None` without rustup, or
/// without an active toolchain).
fn active_toolchain(dir: &Path) -> Option<String> {
    let output = command("rustup").args(["show", "active-toolchain"]).current_dir(dir).stdin(Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    toolchain_name(&String::from_utf8_lossy(&output.stdout)).map(str::to_owned)
}

/// The name in rustup's answer, `<name> (<why>)`; a toolchain given by its
/// path can have spaces in it.
fn toolchain_name(answer: &str) -> Option<&str> {
    let line = answer.lines().next()?;
    let name = line.split_once(" (").map_or(line, |(name, _)| name).trim();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests;
