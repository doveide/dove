//! The team as this dove sees it, per repository: who is in the Live Share
//! session, what each of them has changed, their agents, and what a planned
//! change would conflict with. dove's Live Share layer feeds it; the team
//! guard and the bridge read it.

use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use super::{
    predict::{ConflictSpan, Region, conflicts_detailed},
    wire::{AgentInfo, ChangeKind, FileChange, FileText, WorkState},
};
use crate::tools::util::canonical_key;

/// Someone in the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// Their dove's network identity (`dove_share::PeerId`).
    pub id: String,
    pub name: String,
    /// Lowercase, unique in the session: their agents are
    /// `@<handle>/<agent>`.
    pub handle: String,
}

/// A teammate and what their dove last told this one.
#[derive(Clone, Debug)]
pub struct Teammate {
    pub person: Person,
    pub work: Option<Arc<WorkState>>,
    pub agents: Vec<AgentInfo>,
}

/// A change that would conflict with a teammate's.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlap {
    /// Repo-relative, `/`-separated.
    pub path: String,
    pub person: Person,
    /// Their agent working on the file (by its changed files), else their
    /// lead; `None` when they have no agent.
    pub agent: Option<String>,
    /// What that agent was asked to do.
    pub task: Option<String>,
    /// The conflicting lines. Empty when the file can't be compared line by
    /// line (binary, too large) or one side deleted it: the whole file
    /// conflicts.
    pub regions: Vec<Region>,
    /// Their version of the file (`FileText::hash`; 0 when they deleted
    /// it), to tell when it changes.
    pub their_hash: u64,
}

/// One repository's team.
pub struct Team {
    root: PathBuf,
    inner: Mutex<Inner>,
    version: AtomicU64,
}

#[derive(Default)]
struct Inner {
    /// This dove's own `PeerId`, when known by the Live Share layer.
    me: Option<String>,
    mine: Option<Arc<WorkState>>,
    /// By [`Person::id`].
    people: BTreeMap<String, Teammate>,
}

impl Team {
    fn new(root: PathBuf) -> Team {
        Team { root, inner: Mutex::new(Inner::default()), version: AtomicU64::new(0) }
    }

    /// The repository's root, canonical.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Bumped by every change, for views to tell when to redraw.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
    }

    /// This dove's own `PeerId` in the session, when set.
    pub fn me(&self) -> Option<String> {
        self.lock().me.clone()
    }

    pub fn set_me(&self, id: &str) {
        self.lock().me = Some(id.to_owned());
    }

    /// This dove's own work, as last collected.
    pub fn mine(&self) -> Option<Arc<WorkState>> {
        self.lock().mine.clone()
    }

    pub fn set_mine(&self, work: WorkState) {
        self.lock().mine = Some(Arc::new(work));
        self.changed();
    }

    /// Someone joined (or their name changed).
    pub fn upsert_person(&self, person: Person) {
        let mut inner = self.lock();
        match inner.people.get_mut(&person.id) {
            Some(teammate) => teammate.person = person,
            None => {
                inner.people.insert(person.id.clone(), Teammate { person, work: None, agents: Vec::new() });
            }
        }
        drop(inner);
        self.changed();
    }

    pub fn remove_person(&self, id: &str) {
        self.lock().people.remove(id);
        self.changed();
    }

    pub fn set_work(&self, id: &str, work: WorkState) {
        let updated = {
            let mut inner = self.lock();
            match inner.people.get_mut(id) {
                Some(teammate) => {
                    if teammate.work.as_deref().is_some_and(|current| work.is_older_than(current)) {
                        false
                    } else {
                        teammate.work = Some(Arc::new(work));
                        true
                    }
                }
                None => false,
            }
        };
        if updated {
            self.changed();
        }
    }

    pub fn set_agents(&self, id: &str, agents: Vec<AgentInfo>) {
        if let Some(teammate) = self.lock().people.get_mut(id) {
            teammate.agents = agents;
        }
        self.changed();
    }

    /// Everyone else in the session, by id.
    pub fn teammates(&self) -> Vec<Teammate> {
        self.lock().people.values().cloned().collect()
    }

    /// The teammate whose agents are `@<handle>/…` (case-insensitive).
    pub fn person_by_handle(&self, handle: &str) -> Option<Person> {
        self.lock()
            .people
            .values()
            .find(|teammate| teammate.person.handle.eq_ignore_ascii_case(handle))
            .map(|teammate| teammate.person.clone())
    }

    /// What changing `path` (repo-relative, `/`-separated) from `current`
    /// (the file now; `None`: it doesn't exist) to `planned` (`None`: the
    /// change deletes it) would newly conflict with: per teammate in the
    /// same repository who changed the file, the conflicts this change adds
    /// to those already there.
    pub fn overlaps(&self, path: &str, current: Option<&str>, planned: Option<&str>) -> Vec<Overlap> {
        self.overlaps_content(path, Version::text(current), Version::text(planned))
    }

    /// [`Self::overlaps`] over arbitrary file versions, including binary
    /// (`Version::Opaque`) and unpreviewable shell mutations
    /// (`Version::Unknown`).
    pub fn overlaps_content(&self, path: &str, current: Version<'_>, planned: Version<'_>) -> Vec<Overlap> {
        let (mine, people) = self.snapshot();
        let my_file = mine.as_deref().and_then(|work| work.file(path));
        let my_base = match my_file {
            Some(file) => Version::of(file.base.as_ref()),
            None => current,
        };
        let (before, after) = (current, planned);
        people
            .iter()
            .filter(|teammate| same_repo(mine.as_deref(), teammate.work.as_deref()))
            .flat_map(|teammate| {
                let files: Vec<&FileChange> = teammate
                    .work
                    .as_deref()
                    .map(|work| work.files.iter().filter(|file| file.path == path || file.old_path.as_deref() == Some(path)).collect())
                    .unwrap_or_default();
                files.into_iter().filter_map(move |file| {
                    let theirs = (Version::of(file.base.as_ref()), Version::of(file.current.as_ref()));
                    let rename = Rename {
                        mine: my_file.is_some_and(is_rename),
                        theirs: is_rename(file),
                        same: my_file.is_some_and(|mine_file| same_rename(mine_file, file)),
                    };
                    let regions = match state(my_base, after, theirs, rename) {
                        State::Clear => return None,
                        State::Whole => match state(my_base, before, theirs, rename) {
                            State::Whole => return None,
                            _ => Vec::new(),
                        },
                        State::Lines(regions) => {
                            let known = match state(my_base, before, theirs, rename) {
                                State::Whole => return None,
                                State::Lines(known) => known,
                                State::Clear => Vec::new(),
                            };
                            let new: Vec<Region> = regions
                                .into_iter()
                                .filter(|candidate| !known_conflict(candidate, &known))
                                .map(|candidate| candidate.region)
                                .collect();
                            if new.is_empty() {
                                return None;
                            }
                            new
                        }
                    };
                    Some(overlap(path, teammate, file, regions))
                })
            })
            .collect()
    }

    /// Every file both this dove and a teammate changed whose versions would
    /// conflict, for the health check and the Team panel.
    pub fn conflicts(&self) -> Vec<Overlap> {
        let (mine, people) = self.snapshot();
        let Some(mine) = mine else { return Vec::new() };
        let mut found = Vec::new();
        for teammate in people.iter().filter(|teammate| same_repo(Some(&mine), teammate.work.as_deref())) {
            let Some(work) = teammate.work.as_deref() else { continue };
            for file in &mine.files {
                for theirs in work.files.iter().filter(|theirs| same_identity(file, theirs)) {
                    let mine_versions = (Version::of(file.base.as_ref()), Version::of(file.current.as_ref()));
                    let their_versions = (Version::of(theirs.base.as_ref()), Version::of(theirs.current.as_ref()));
                    let rename = Rename { mine: is_rename(file), theirs: is_rename(theirs), same: same_rename(file, theirs) };
                    let regions = match state(mine_versions.0, mine_versions.1, their_versions, rename) {
                        State::Clear => continue,
                        State::Whole => Vec::new(),
                        State::Lines(regions) => regions.into_iter().map(|span| span.region).collect(),
                    };
                    found.push(overlap(&file.path, teammate, theirs, regions));
                }
            }
        }
        found
    }

    /// This dove's work and its teammates, as they are now.
    fn snapshot(&self) -> (Option<Arc<WorkState>>, Vec<Teammate>) {
        let inner = self.lock();
        (inner.mine.clone(), inner.people.values().cloned().collect())
    }
}

/// Two doves' work is in the same repository; fails closed when either side's
/// work or repository identity is not yet known.
fn same_repo(mine: Option<&WorkState>, theirs: Option<&WorkState>) -> bool {
    match (mine, theirs) {
        (Some(mine), Some(theirs)) => mine.repo.same_repo(&theirs.repo),
        _ => false,
    }
}

/// A version of a file as far as it can be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version<'a> {
    Absent,
    /// Binary or too large: known by its hash only.
    Opaque(u64),
    /// An unpreviewable mutation (such as an in-place shell command):
    /// always differs from the base and conflicts whole-file when the
    /// teammate changed the file.
    Unknown,
    Text(&'a str),
}

impl<'a> Version<'a> {
    fn of(file: Option<&'a FileText>) -> Self {
        match file {
            None => Version::Absent,
            Some(FileText { text: Some(text), .. }) => Version::Text(text),
            Some(FileText { hash, .. }) => Version::Opaque(*hash),
        }
    }

    pub fn text(text: Option<&'a str>) -> Self {
        text.map_or(Version::Absent, Version::Text)
    }

    /// Its lines (none when it doesn't exist).
    fn lines(self) -> &'a str {
        match self {
            Version::Text(text) => text,
            _ => "",
        }
    }

    fn differs(self, other: Version<'_>) -> bool {
        let hash = |text: &str| xxhash_rust::xxh64::xxh64(text.as_bytes(), 0);
        match (self, other) {
            (Version::Unknown, _) | (_, Version::Unknown) => true,
            (Version::Absent, Version::Absent) => false,
            (Version::Text(a), Version::Text(b)) => {
                a != b && ((!a.contains('\r') && !b.contains('\r')) || a.replace("\r\n", "\n") != b.replace("\r\n", "\n"))
            }
            (Version::Opaque(a), Version::Opaque(b)) => a != b,
            (Version::Text(text), Version::Opaque(other)) | (Version::Opaque(other), Version::Text(text)) => hash(text) != other,
            _ => true,
        }
    }
}

/// Rename metadata for a pair of changes to the same logical file.
#[derive(Clone, Copy, Debug, Default)]
struct Rename {
    mine: bool,
    theirs: bool,
    /// Both sides performed the exact same rename (`old_path` → `path`).
    same: bool,
}

fn is_rename(file: &FileChange) -> bool {
    file.kind == ChangeKind::Renamed || file.old_path.as_deref().is_some_and(|old| old != file.path)
}

fn same_rename(a: &FileChange, b: &FileChange) -> bool {
    is_rename(a) && is_rename(b) && a.path == b.path && a.old_path == b.old_path
}

fn same_identity(a: &FileChange, b: &FileChange) -> bool {
    a.path == b.path
        || a.old_path.as_deref() == Some(b.path.as_str())
        || b.old_path.as_deref() == Some(a.path.as_str())
        || (a.old_path.is_some() && a.old_path == b.old_path)
}

/// Whether `candidate` was already completely present in `known` (same or
/// narrower `theirs` range and every locally modified `my_base` span already
/// covered by `known`, so expanding a local edit into more of the teammate's
/// hunk is never suppressed).
fn known_conflict(candidate: &ConflictSpan, known: &[ConflictSpan]) -> bool {
    known.iter().any(|prev| {
        prev.region.theirs.start <= candidate.region.theirs.start
            && candidate.region.theirs.end <= prev.region.theirs.end
            && candidate.ours_base.iter().all(|span| covered(span, &prev.ours_base))
    })
}

/// Whether every line (or insertion point) in `span` is covered by the
/// sorted, disjoint ranges in `known`.
fn covered(span: &Range<usize>, known: &[Range<usize>]) -> bool {
    if span.is_empty() {
        return known.iter().any(|prev| prev.start <= span.start && span.start <= prev.end);
    }
    let mut cursor = span.start;
    for prev in known {
        if prev.end <= cursor {
            continue;
        }
        if prev.start > cursor {
            return false;
        }
        cursor = cursor.max(prev.end);
        if cursor >= span.end {
            return true;
        }
    }
    cursor >= span.end
}

/// How my version of a file stands against a teammate's.
enum State {
    Clear,
    /// One side deleted or renamed it divergently while the other changed it,
    /// or it can't be compared line by line and both changed it.
    Whole,
    Lines(Vec<ConflictSpan>),
}

/// My version `mine` (from `my_base`) against theirs (`(base, current)`).
fn state(my_base: Version, mine: Version, (their_base, theirs): (Version, Version), rename: Rename) -> State {
    let my_text_changed = my_base.differs(mine);
    let their_text_changed = their_base.differs(theirs);
    let my_changed = my_text_changed || rename.mine;
    let their_changed = their_text_changed || rename.theirs;
    if !my_changed || !their_changed {
        return State::Clear;
    }
    if (rename.mine || rename.theirs) && !rename.same {
        return State::Whole;
    }
    if rename.same && (!my_text_changed || !their_text_changed) {
        return State::Clear;
    }
    match (mine, theirs) {
        (Version::Absent, Version::Absent) => return State::Clear,
        (Version::Absent, _) | (_, Version::Absent) => return State::Whole,
        _ => {}
    }
    if [my_base, mine, their_base, theirs].iter().any(|version| matches!(version, Version::Opaque(_) | Version::Unknown)) {
        return State::Whole;
    }
    let regions = conflicts_detailed(my_base.lines(), mine.lines(), their_base.lines(), theirs.lines());
    if regions.is_empty() { State::Clear } else { State::Lines(regions) }
}

/// An overlap with `teammate` over `path` (their change `file`), with who
/// on their side works on it.
fn overlap(path: &str, teammate: &Teammate, file: &FileChange, regions: Vec<Region>) -> Overlap {
    let names = |agent: &AgentInfo| agent.files.iter().any(|changed| changed == path || *changed == file.path);
    let agent = teammate.agents.iter().find(|agent| names(agent)).or_else(|| teammate.agents.iter().find(|agent| agent.lead));
    Overlap {
        path: path.to_owned(),
        person: teammate.person.clone(),
        agent: agent.map(|agent| agent.name.clone()),
        task: agent.and_then(|agent| agent.task.clone()),
        regions,
        their_hash: file.current.as_ref().map_or(0, |current| current.hash),
    }
}

/// The repositories this dove shares.
pub struct Registry {
    teams: Mutex<Vec<Arc<Team>>>,
    listeners: Mutex<Vec<Arc<dyn Fn(&Path) + Send + Sync>>>,
}

static REGISTRY: LazyLock<Registry> = LazyLock::new(|| Registry { teams: Mutex::new(Vec::new()), listeners: Mutex::new(Vec::new()) });

/// The process's registry.
pub fn registry() -> &'static Registry {
    &REGISTRY
}

impl Registry {
    fn teams(&self) -> MutexGuard<'_, Vec<Arc<Team>>> {
        self.teams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start sharing the repository at `root` (its team, created on first
    /// use).
    pub fn open(&self, root: &Path) -> Arc<Team> {
        let root = canonical_key(root);
        let mut teams = self.teams();
        if let Some(team) = teams.iter().find(|team| team.root == root) {
            return team.clone();
        }
        let team = Arc::new(Team::new(root));
        teams.push(team.clone());
        team
    }

    /// Stop sharing the repository at `root`.
    pub fn close(&self, root: &Path) {
        let root = canonical_key(root);
        self.teams().retain(|team| team.root != root);
    }

    pub fn team(&self, root: &Path) -> Option<Arc<Team>> {
        let root = canonical_key(root);
        self.teams().iter().find(|team| team.root == root).cloned()
    }

    /// Whether any repository is shared (nothing to check when none is).
    pub fn sharing(&self) -> bool {
        !self.teams().is_empty()
    }

    /// The team whose repository holds `path` (absolute), and the path
    /// relative to its root, `/`-separated.
    pub fn for_path(&self, path: &Path) -> Option<(Arc<Team>, String)> {
        if !self.sharing() {
            return None;
        }
        let path = canonical_key(path);
        self.teams().iter().find_map(|team| {
            let rest = path.strip_prefix(&team.root).ok()?;
            let parts: Vec<_> = rest.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
            (!parts.is_empty()).then(|| (team.clone(), parts.join("/")))
        })
    }

    /// Current handles of `peer_id` (immutable [`Person::id`]) across all
    /// shared repositories.
    pub fn handles_for_peer(&self, peer_id: &str) -> Vec<String> {
        let teams = self.teams().clone();
        let mut out = Vec::new();
        for team in teams {
            if let Some(teammate) = team.teammates().into_iter().find(|t| t.person.id == peer_id)
                && !out.iter().any(|h: &String| h.eq_ignore_ascii_case(&teammate.person.handle))
            {
                out.push(teammate.person.handle);
            }
        }
        out
    }

    /// Call `listener` with a shared repository's root whenever an agent
    /// changed a file in it.
    pub fn on_local_change(&self, listener: Arc<dyn Fn(&Path) + Send + Sync>) {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).push(listener);
    }

    /// An agent changed `path` (absolute): tell the listeners, when it is in
    /// a shared repository.
    pub fn local_changed(&self, path: &Path) {
        let Some((team, _)) = self.for_path(path) else { return };
        let listeners = self.listeners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            listener(team.root());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::wire::{ChangeKind, RepoIdentity};

    fn version(text: &str) -> FileText {
        FileText::new(text.as_bytes())
    }

    fn change(path: &str, base: Option<&str>, current: Option<&str>) -> FileChange {
        let kind = match (base, current) {
            (None, _) => ChangeKind::Added,
            (_, None) => ChangeKind::Deleted,
            _ => ChangeKind::Modified,
        };
        FileChange { path: path.into(), old_path: None, kind, base: base.map(version), current: current.map(version) }
    }

    fn work(remote: &str, files: Vec<FileChange>) -> WorkState {
        WorkState {
            repo: RepoIdentity { remotes: vec![remote.into()], root: None },
            branch: Some("main".into()),
            head: "h".into(),
            default_ref: None,
            base: None,
            ahead: 0,
            behind: 0,
            files,
            truncated: false,
            at_ms: 0,
            seq: 0,
        }
    }

    fn agent(name: &str, lead: bool, task: &str, files: &[&str]) -> AgentInfo {
        AgentInfo {
            name: name.into(),
            role: "main".into(),
            lead,
            status: "working".into(),
            task: Some(task.into()),
            activity: None,
            files: files.iter().map(|file| (*file).to_owned()).collect(),
        }
    }

    fn lines(count: usize) -> String {
        (0..count).map(|n| format!("l{n}\n")).collect()
    }

    /// `text` with line `at` set to `to`.
    fn set(text: &str, at: usize, to: &str) -> String {
        text.lines().enumerate().map(|(n, line)| format!("{}\n", if n == at { to } else { line })).collect()
    }

    fn team_with(id: &str, theirs: WorkState) -> Team {
        let team = Team::new(PathBuf::from("repo"));
        team.upsert_person(Person { id: id.into(), name: "Alice".into(), handle: "alice".into() });
        team.set_work(id, theirs);
        team
    }

    #[test]
    fn a_planned_change_over_their_lines_overlaps_and_names_their_agent() {
        let base = lines(20);
        let theirs = set(&base, 10, "theirs");
        let team = team_with("p1", work("github.com/a/b", vec![change("src/a.rs", Some(&base), Some(&theirs))]));
        team.set_agents("p1", vec![agent("Flock", true, "lead the work", &[]), agent("Worker1", false, "add CSV import", &["src/a.rs"])]);
        team.set_mine(work("github.com/a/b", Vec::new()));

        let found = team.overlaps("src/a.rs", Some(&base), Some(&set(&base, 10, "mine")));
        assert_eq!(found.len(), 1, "{found:?}");
        let overlap = &found[0];
        assert_eq!((overlap.path.as_str(), overlap.person.handle.as_str()), ("src/a.rs", "alice"));
        assert_eq!(overlap.agent.as_deref(), Some("Worker1"));
        assert_eq!(overlap.task.as_deref(), Some("add CSV import"));
        assert_eq!(overlap.their_hash, version(&theirs).hash);
        assert_eq!(overlap.regions.len(), 1);
        assert_eq!((overlap.regions[0].ours_text.as_str(), overlap.regions[0].theirs_text.as_str()), ("mine\n", "theirs\n"));

        // Elsewhere in the file, or in another file: nothing.
        assert!(team.overlaps("src/a.rs", Some(&base), Some(&set(&base, 2, "mine"))).is_empty());
        assert!(team.overlaps("src/b.rs", Some(&base), Some(&set(&base, 10, "mine"))).is_empty());

        // No agent on the file: their lead; no agents at all: none.
        team.set_agents("p1", vec![agent("Flock", true, "lead the work", &[])]);
        let found = team.overlaps("src/a.rs", Some(&base), Some(&set(&base, 10, "mine")));
        assert_eq!((found[0].agent.as_deref(), found[0].task.as_deref()), (Some("Flock"), Some("lead the work")));
        team.set_agents("p1", Vec::new());
        let found = team.overlaps("src/a.rs", Some(&base), Some(&set(&base, 10, "mine")));
        assert_eq!((found[0].agent.clone(), found[0].task.clone()), (None, None));
    }

    #[test]
    fn only_new_conflicts_count() {
        let base = lines(20);
        let theirs = set(&base, 10, "theirs");
        let team = team_with("p1", work("github.com/a/b", vec![change("a.rs", Some(&base), Some(&theirs))]));
        // I already changed line 10: that conflict is there before the edit.
        let current = set(&base, 10, "mine");
        team.set_mine(work("github.com/a/b", vec![change("a.rs", Some(&base), Some(&current))]));
        assert!(team.overlaps("a.rs", Some(&current), Some(&set(&base, 10, "mine again"))).is_empty());
        // Touching another of their lines is new.
        let theirs = set(&set(&base, 10, "theirs"), 15, "theirs too");
        team.set_work("p1", work("github.com/a/b", vec![change("a.rs", Some(&base), Some(&theirs))]));
        let found = team.overlaps("a.rs", Some(&current), Some(&set(&current, 15, "mine")));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].regions.iter().map(|region| region.theirs.clone()).collect::<Vec<_>>(), vec![15..16]);
        // And the standing one shows in `conflicts`.
        let all = team.conflicts();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].regions.iter().map(|region| region.theirs.clone()).collect::<Vec<_>>(), vec![10..11]);
    }

    #[test]
    fn different_bases_compare_each_side_against_its_own() {
        let their_base = lines(20);
        // My branch is on a later base with an upstream edit at line 5.
        let my_base = set(&their_base, 5, "upstream");
        let theirs = set(&their_base, 12, "theirs");
        let team = team_with("p1", work("github.com/a/b", vec![change("a.rs", Some(&their_base), Some(&theirs))]));
        let current = set(&my_base, 2, "mine");
        team.set_mine(work("github.com/a/b", vec![change("a.rs", Some(&my_base), Some(&current))]));
        // The upstream line differs from theirs but is nobody's change.
        assert!(team.overlaps("a.rs", Some(&current), Some(&set(&current, 6, "more"))).is_empty());
        assert!(team.conflicts().is_empty());
        let found = team.overlaps("a.rs", Some(&current), Some(&set(&current, 12, "mine")));
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn deleting_what_they_changed_and_changing_what_they_deleted_overlap_whole() {
        let base = lines(5);
        let team = team_with(
            "p1",
            work(
                "github.com/a/b",
                vec![change("changed.rs", Some(&base), Some(&set(&base, 1, "theirs"))), change("gone.rs", Some(&base), None)],
            ),
        );
        team.set_mine(work("github.com/a/b", Vec::new()));
        let found = team.overlaps("changed.rs", Some(&base), None);
        assert_eq!(found.len(), 1);
        assert!(found[0].regions.is_empty());
        assert_ne!(found[0].their_hash, 0);

        let found = team.overlaps("gone.rs", Some(&base), Some(&set(&base, 3, "mine")));
        assert_eq!(found.len(), 1);
        assert!(found[0].regions.is_empty());
        assert_eq!(found[0].their_hash, 0);
        // Both deleting it is no conflict.
        assert!(team.overlaps("gone.rs", Some(&base), None).is_empty());
    }

    #[test]
    fn binary_files_both_changed_overlap_whole() {
        let binary = |byte: u8| FileText { hash: u64::from(byte), text: None };
        let theirs = FileChange {
            path: "img.png".into(),
            old_path: None,
            kind: ChangeKind::Modified,
            base: Some(binary(1)),
            current: Some(binary(2)),
        };
        let team = team_with("p1", work("github.com/a/b", vec![theirs.clone()]));
        team.set_mine(work("github.com/a/b", vec![FileChange { current: Some(binary(3)), ..theirs }]));
        let all = team.conflicts();
        assert_eq!(all.len(), 1);
        assert!(all[0].regions.is_empty());
        assert_eq!(all[0].their_hash, 2);
    }

    #[test]
    fn other_repositories_and_unknown_work_fail_closed() {
        let base = lines(5);
        let theirs = work("github.com/other/repo", vec![change("a.rs", Some(&base), Some(&set(&base, 1, "theirs")))]);
        let team = team_with("p1", theirs.clone());
        team.set_mine(work("github.com/a/b", Vec::new()));
        assert!(team.overlaps("a.rs", Some(&base), Some(&set(&base, 1, "mine"))).is_empty());

        // Unknown local work (`mine == None`): fails closed (no false overlap).
        let uncollected = team_with("p1", theirs);
        assert!(uncollected.overlaps("a.rs", Some(&base), Some(&set(&base, 1, "mine"))).is_empty());
        assert!(uncollected.conflicts().is_empty());

        // Unknown teammate work (`theirs == None`): fails closed.
        let no_theirs = Team::new(PathBuf::from("repo"));
        no_theirs.upsert_person(Person { id: "p1".into(), name: "Alice".into(), handle: "alice".into() });
        no_theirs.set_mine(work("github.com/a/b", Vec::new()));
        assert!(no_theirs.overlaps("a.rs", Some(&base), Some(&set(&base, 1, "mine"))).is_empty());

        // Empty `RepoIdentity` on either side: fails closed.
        let mut unknown_repo = work("github.com/a/b", vec![change("a.rs", Some(&base), Some(&set(&base, 1, "theirs")))]);
        unknown_repo.repo = RepoIdentity::default();
        let empty_id = team_with("p1", unknown_repo);
        empty_id.set_mine(work("github.com/a/b", Vec::new()));
        assert!(empty_id.overlaps("a.rs", Some(&base), Some(&set(&base, 1, "mine"))).is_empty());
    }

    #[test]
    fn stale_work_state_never_overwrites_newer_snapshot() {
        let mut newer = work("github.com/a/b", Vec::new());
        newer.head = "newer".into();
        newer.at_ms = 2000;
        newer.seq = 2;

        let mut older = work("github.com/a/b", Vec::new());
        older.head = "older".into();
        older.at_ms = 1000;
        older.seq = 1;

        let team = team_with("p1", newer.clone());
        let version = team.version();

        // Out-of-order older sequenced snapshot is discarded without bumping version.
        team.set_work("p1", older);
        assert_eq!(team.version(), version);
        assert_eq!(team.teammates()[0].work.as_deref().map(|w| w.head.as_str()), Some("newer"));

        // Newer seq wins even if wall clock jumped backward.
        let mut seq3_clock_back = work("github.com/a/b", Vec::new());
        seq3_clock_back.head = "seq3".into();
        seq3_clock_back.at_ms = 1500;
        seq3_clock_back.seq = 3;
        team.set_work("p1", seq3_clock_back);
        assert_eq!(team.version(), version + 1);
        assert_eq!(team.teammates()[0].work.as_deref().map(|w| w.head.as_str()), Some("seq3"));

        // Legacy unsequenced snapshots (seq == 0) fall back to at_ms.
        let mut legacy_new = work("github.com/a/b", Vec::new());
        legacy_new.head = "legacy-new".into();
        legacy_new.at_ms = 5000;
        let mut legacy_old = work("github.com/a/b", Vec::new());
        legacy_old.head = "legacy-old".into();
        legacy_old.at_ms = 4000;

        let legacy_team = team_with("p2", legacy_new);
        let legacy_version = legacy_team.version();
        legacy_team.set_work("p2", legacy_old);
        assert_eq!(legacy_team.version(), legacy_version);
        assert_eq!(legacy_team.teammates()[0].work.as_deref().map(|w| w.head.as_str()), Some("legacy-new"));
    }

    #[test]
    fn pure_git_mv_reports_overlap_and_conflict() {
        let orig = lines(20);
        let edited = set(&orig, 5, "mine_5");
        let pure_mv = FileChange {
            path: "new.rs".into(),
            old_path: Some("old.rs".into()),
            kind: ChangeKind::Renamed,
            base: Some(version(&orig)),
            current: Some(version(&orig)),
        };
        let team = team_with("alice", work("github.com/a/b", vec![pure_mv.clone()]));
        team.set_mine(work("github.com/a/b", vec![change("old.rs", Some(&orig), Some(&edited))]));

        let overlaps = team.overlaps("old.rs", Some(&orig), Some(&edited));
        assert_eq!(overlaps.len(), 1, "pure git mv must overlap local edit: {overlaps:?}");
        assert!(overlaps[0].regions.is_empty());

        let conflicts = team.conflicts();
        assert_eq!(conflicts.len(), 1, "pure git mv must show in conflicts: {conflicts:?}");
        assert!(conflicts[0].regions.is_empty());

        // No-op edit (identical content) still produces no overlap.
        assert!(team.overlaps("old.rs", Some(&orig), Some(&orig)).is_empty());

        // Symmetric: I did pure git mv old.rs -> new.rs, teammate modified old.rs.
        let team = team_with("alice", work("github.com/a/b", vec![change("old.rs", Some(&orig), Some(&edited))]));
        team.set_mine(work("github.com/a/b", vec![pure_mv.clone()]));
        assert_eq!(team.conflicts().len(), 1);

        // Divergent pure renames (old.rs -> new.rs vs old.rs -> other.rs) conflict.
        let other_mv = FileChange { path: "other.rs".into(), ..pure_mv.clone() };
        let team = team_with("alice", work("github.com/a/b", vec![pure_mv.clone()]));
        team.set_mine(work("github.com/a/b", vec![other_mv]));
        assert_eq!(team.conflicts().len(), 1);

        // Identical pure renames on both sides (old.rs -> new.rs) do NOT conflict.
        let team = team_with("alice", work("github.com/a/b", vec![pure_mv.clone()]));
        team.set_mine(work("github.com/a/b", vec![pure_mv]));
        assert!(team.conflicts().is_empty());

        // Real `git mv old.rs new.rs` collected through `dove_git::workstate::collect`.
        let dir = std::env::temp_dir().join(format!("dove-pure-git-mv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git").current_dir(&dir).args(args).status().unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "core.autocrlf", "false"]);
        std::fs::write(dir.join("old.rs"), &orig).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);
        git(&["mv", "old.rs", "new.rs"]);

        let caps = dove_git::workstate::Caps { max_files: 200, max_file_bytes: 1024 * 1024, max_total_bytes: 16 * 1024 * 1024 };
        let collected = dove_git::workstate::collect(&dir, &caps).expect("collect");
        let work_alice = WorkState {
            repo: RepoIdentity { remotes: Vec::new(), root: collected.root_commit },
            branch: collected.branch,
            head: collected.head,
            default_ref: collected.default_ref,
            base: collected.base,
            ahead: collected.ahead,
            behind: collected.behind,
            files: collected
                .files
                .into_iter()
                .map(|f| FileChange {
                    path: f.path,
                    old_path: f.old_path,
                    kind: match f.kind {
                        dove_git::workstate::FileKind::Added => ChangeKind::Added,
                        dove_git::workstate::FileKind::Modified => ChangeKind::Modified,
                        dove_git::workstate::FileKind::Deleted => ChangeKind::Deleted,
                        dove_git::workstate::FileKind::Renamed => ChangeKind::Renamed,
                    },
                    base: f.base.map(|b| FileText::with_hash(b.hash, b.bytes.as_deref())),
                    current: f.current.map(|b| FileText::with_hash(b.hash, b.bytes.as_deref())),
                })
                .collect(),
            truncated: collected.truncated,
            at_ms: 1000,
            seq: 0,
        };
        let renamed = work_alice.file("old.rs").expect("rename tracked via old_path");
        assert_eq!(renamed.kind, ChangeKind::Renamed);
        assert_eq!(renamed.base, renamed.current);

        let team = team_with("alice", work_alice.clone());
        team.set_mine(WorkState { files: vec![change("old.rs", Some(&orig), Some(&edited))], ..work_alice });
        assert_eq!(team.overlaps("old.rs", Some(&orig), Some(&edited)).len(), 1);
        assert_eq!(team.conflicts().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hunk_expansion_inside_teammates_block_is_not_suppressed() {
        let base = lines(30);
        // Teammate edited lines 10..20.
        let theirs: String = base
            .lines()
            .enumerate()
            .map(|(i, l)| format!("{}\n", if (10..20).contains(&i) { format!("alice_{i}") } else { l.into() }))
            .collect();
        // I already edited line 10.
        let current = set(&base, 10, "mine_10");
        // Now I expand into lines 12..18 (brand-new clobbers inside Alice's 10..20 hunk).
        let planned: String = base
            .lines()
            .enumerate()
            .map(|(i, l)| {
                let next = if i == 10 {
                    "mine_10".to_owned()
                } else if (12..18).contains(&i) {
                    format!("mine_clobber_{i}")
                } else {
                    l.to_owned()
                };
                format!("{next}\n")
            })
            .collect();

        let team = team_with("alice", work("github.com/a/b", vec![change("src/api.rs", Some(&base), Some(&theirs))]));
        team.set_mine(work("github.com/a/b", vec![change("src/api.rs", Some(&base), Some(&current))]));

        // Expanding into lines 12..18 must be reported.
        let found = team.overlaps("src/api.rs", Some(&current), Some(&planned));
        assert_eq!(found.len(), 1, "hunk expansion into 12..18 must not be suppressed: {found:?}");
        assert_eq!(found[0].regions.len(), 1);
        assert_eq!(found[0].regions[0].theirs, 10..20);

        // Adjacent expansion (10..11 -> 10..12) must also be reported.
        let adjacent = set(&current, 11, "mine_11");
        assert_eq!(team.overlaps("src/api.rs", Some(&current), Some(&adjacent)).len(), 1);

        // Editing only the same already-conflicting line 10 stays suppressed.
        let same_line = set(&current, 10, "mine_10_v2");
        assert!(team.overlaps("src/api.rs", Some(&current), Some(&same_line)).is_empty());

        // Editing an unrelated line (line 2) while line 10 already conflicts stays suppressed.
        let unrelated = set(&current, 2, "mine_2");
        assert!(team.overlaps("src/api.rs", Some(&current), Some(&unrelated)).is_empty());
    }

    #[test]
    fn opaque_and_unknown_versions_trigger_whole_file_overlaps() {
        let bin_v1 = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xfe\xfd\x00\x01\x02";
        let bin_v2 = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xfe\xfd\x00\x99\x88";
        let h1 = FileText::new(bin_v1).hash;
        let team = team_with(
            "alice",
            work(
                "github.com/a/b",
                vec![FileChange {
                    path: "logo.png".into(),
                    old_path: None,
                    kind: ChangeKind::Modified,
                    base: Some(FileText::new(bin_v1)),
                    current: Some(FileText::new(bin_v2)),
                }],
            ),
        );
        team.set_mine(work("github.com/a/b", Vec::new()));

        // Overwrite binary with text.
        assert_eq!(team.overlaps_content("logo.png", Version::Opaque(h1), Version::Text("overwritten")).len(), 1);
        // Delete binary.
        assert_eq!(team.overlaps_content("logo.png", Version::Opaque(h1), Version::Absent).len(), 1);
        // Unknown bash mutation.
        assert_eq!(team.overlaps_content("logo.png", Version::Opaque(h1), Version::Unknown).len(), 1);
        // Unchanged binary produces no overlap.
        assert!(team.overlaps_content("logo.png", Version::Opaque(h1), Version::Opaque(h1)).is_empty());
    }
}
