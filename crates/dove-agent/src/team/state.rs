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
    predict::{Region, conflicts},
    wire::{AgentInfo, FileChange, FileText, WorkState},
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
        let (mine, people) = self.snapshot();
        let my_base = match mine.as_deref().and_then(|work| work.file(path)) {
            Some(file) => Version::of(file.base.as_ref()),
            None => Version::text(current),
        };
        let (before, after) = (Version::text(current), Version::text(planned));
        people
            .iter()
            .filter(|teammate| same_repo(mine.as_deref(), teammate.work.as_deref()))
            .filter_map(|teammate| {
                let file = teammate.work.as_deref()?.file(path)?;
                let theirs = (Version::of(file.base.as_ref()), Version::of(file.current.as_ref()));
                let regions = match state(my_base, after, theirs) {
                    State::Clear => return None,
                    State::Whole => match state(my_base, before, theirs) {
                        State::Whole => return None,
                        _ => Vec::new(),
                    },
                    State::Lines(regions) => {
                        // Their side doesn't move: its lines tell a region
                        // already there from a new one.
                        let known: Vec<Range<usize>> = match state(my_base, before, theirs) {
                            State::Whole => return None,
                            State::Lines(known) => known.into_iter().map(|region| region.theirs).collect(),
                            State::Clear => Vec::new(),
                        };
                        let new: Vec<Region> = regions.into_iter().filter(|region| !known.contains(&region.theirs)).collect();
                        if new.is_empty() {
                            return None;
                        }
                        new
                    }
                };
                Some(overlap(path, teammate, file, regions))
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
                let Some(theirs) = work.file(&file.path).or_else(|| file.old_path.as_deref().and_then(|old| work.file(old))) else {
                    continue;
                };
                let mine = (Version::of(file.base.as_ref()), Version::of(file.current.as_ref()));
                let regions = match state(mine.0, mine.1, (Version::of(theirs.base.as_ref()), Version::of(theirs.current.as_ref()))) {
                    State::Clear => continue,
                    State::Whole => Vec::new(),
                    State::Lines(regions) => regions,
                };
                found.push(overlap(&file.path, teammate, theirs, regions));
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

/// Two doves' work is in the same repository; unknown work is assumed to be.
fn same_repo(mine: Option<&WorkState>, theirs: Option<&WorkState>) -> bool {
    match (mine, theirs) {
        (Some(mine), Some(theirs)) => mine.repo.same_repo(&theirs.repo),
        _ => true,
    }
}

/// A version of a file as far as it can be compared.
#[derive(Clone, Copy, Debug)]
enum Version<'a> {
    Absent,
    /// Binary or too large: known by its hash only.
    Opaque(u64),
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

    fn text(text: Option<&'a str>) -> Self {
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

/// How my version of a file stands against a teammate's.
enum State {
    Clear,
    /// One side deleted it and the other changed it, or it can't be
    /// compared line by line and both changed it.
    Whole,
    Lines(Vec<Region>),
}

/// My version `mine` (from `my_base`) against theirs (`(base, current)`).
fn state(my_base: Version, mine: Version, (their_base, theirs): (Version, Version)) -> State {
    if !my_base.differs(mine) || !their_base.differs(theirs) {
        return State::Clear;
    }
    match (mine, theirs) {
        (Version::Absent, Version::Absent) => return State::Clear,
        (Version::Absent, _) | (_, Version::Absent) => return State::Whole,
        _ => {}
    }
    if [my_base, mine, their_base, theirs].iter().any(|version| matches!(version, Version::Opaque(_))) {
        return State::Whole;
    }
    let regions = conflicts(my_base.lines(), mine.lines(), their_base.lines(), theirs.lines());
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
    fn other_repositories_dont_count() {
        let base = lines(5);
        let team = team_with("p1", work("github.com/other/repo", vec![change("a.rs", Some(&base), Some(&set(&base, 1, "theirs")))]));
        team.set_mine(work("github.com/a/b", Vec::new()));
        assert!(team.overlaps("a.rs", Some(&base), Some(&set(&base, 1, "mine"))).is_empty());
        // Unknown work of mine: assumed the same repository.
        let team = team_with("p1", work("github.com/other/repo", vec![change("a.rs", Some(&base), Some(&set(&base, 1, "theirs")))]));
        assert_eq!(team.overlaps("a.rs", Some(&base), Some(&set(&base, 1, "mine"))).len(), 1);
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
}
