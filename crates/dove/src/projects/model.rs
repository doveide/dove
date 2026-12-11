//! The projects of a window as plain data: which are open and which one is
//! shown, the recently opened ones and what settings keep of them. Nothing
//! here touches GPUI, so it is tested without a window.

use std::path::{Path, PathBuf};

use dove_os::paths::same_path;
use serde::{Deserialize, Serialize};

/// Recently opened projects kept, most recent first.
pub const MAX_RECENT: usize = 24;

/// How the All projects view lays its projects out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DashboardView {
    /// Cards with each project's live agents, approvals and activity.
    #[default]
    Live,
    /// Compact cards: name, branch, status.
    Grid,
    /// One row per project.
    List,
}

impl DashboardView {
    pub const ALL: [DashboardView; 3] = [DashboardView::Live, DashboardView::Grid, DashboardView::List];

    pub fn label(self) -> &'static str {
        match self {
            DashboardView::Live => "Live",
            DashboardView::Grid => "Grid",
            DashboardView::List => "List",
        }
    }
}

/// A project opened before, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentProject {
    pub path: PathBuf,
    /// When it was last opened or shown, in Unix seconds.
    pub opened: i64,
}

/// What settings keep of the projects (`projects` in settings.json).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectsSettings {
    /// The projects open in the main window, in pill order. Each keeps its
    /// own dock layout under `layouts/`.
    pub open: Vec<PathBuf>,
    /// The one shown.
    pub active: Option<PathBuf>,
    /// Recently opened projects, most recent first.
    pub recent: Vec<RecentProject>,
    /// The All projects view's layout.
    pub view: DashboardView,
    /// Whether the recent projects were seeded from the layout files (once).
    pub seeded: bool,
    /// The main window was left with no project open: the next launch
    /// opens none either (a folder given on the command line still opens).
    pub none_open: bool,
    /// Projects pinned to the top of the start screen's list, in pin order.
    pub pinned: Vec<PathBuf>,
    /// The other windows open at the last save (the main window's projects
    /// are `open`), in the order they opened: a launch opens each again.
    pub windows: Vec<WindowProjects>,
}

/// Another window's projects, as settings keep them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowProjects {
    /// In pill order.
    pub open: Vec<PathBuf>,
    /// The one shown.
    pub active: Option<PathBuf>,
}

/// The projects open in a window, in pill order, and the one shown. Empty
/// when the window has no project open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSet {
    roots: Vec<PathBuf>,
    active: usize,
}

impl OpenSet {
    pub fn new(root: PathBuf) -> Self {
        Self { roots: vec![root], active: 0 }
    }

    /// Insert an inactive project at `ix` without changing the active project.
    /// Returns `(index, inserted)` — `inserted` is `false` when `root` was
    /// already present so callers keep parallel `Vec<OpenProject>` aligned.
    pub fn insert_inactive(&mut self, ix: usize, root: PathBuf) -> (usize, bool) {
        if let Some(existing) = self.roots.iter().position(|r| same_path(r, &root)) {
            return (existing, false);
        }
        let pos = ix.min(self.roots.len());
        self.roots.insert(pos, root);
        if self.roots.len() > 1 && pos <= self.active {
            self.active += 1;
        }
        (pos, true)
    }

    /// No project open.
    pub fn empty() -> Self {
        Self { roots: Vec::new(), active: 0 }
    }

    /// The set a launch restores: the stored open projects that still exist
    /// (`keep`), else none when the window was left without a project, else
    /// the last folder of settings written before projects existed, else
    /// `fallback`. A folder given on the command line is opened (or shown,
    /// when already open); otherwise the stored active project is shown.
    pub fn restore(
        stored: &ProjectsSettings,
        last_folder: Option<&Path>,
        explicit: Option<PathBuf>,
        fallback: PathBuf,
        keep: impl Fn(&Path) -> bool,
    ) -> Self {
        let mut roots: Vec<PathBuf> = Vec::with_capacity(stored.open.len().max(1));
        for root in &stored.open {
            if keep(root) && !roots.iter().any(|open| same_path(open, root)) {
                roots.push(root.clone());
            }
        }
        if roots.is_empty() && stored.none_open && explicit.is_none() {
            return Self::empty();
        }
        if roots.is_empty()
            && !stored.none_open
            && let Some(last) = last_folder.filter(|last| keep(last))
        {
            roots.push(last.to_path_buf());
        }
        if roots.is_empty() {
            roots.push(explicit.clone().unwrap_or(fallback));
        }
        let mut set = Self { roots, active: 0 };
        if let Some(root) = explicit {
            set.open(root);
        } else if let Some(ix) = stored.active.as_deref().and_then(|active| set.position(active)) {
            set.active = ix;
        }
        set
    }

    /// Another window's set, as `kept`: its projects still there (`keep`)
    /// and not open in a window before it (`taken`), its shown one shown.
    /// Empty when none is left.
    pub fn of_window(kept: &WindowProjects, taken: &[PathBuf], keep: impl Fn(&Path) -> bool) -> Self {
        let mut roots: Vec<PathBuf> = Vec::with_capacity(kept.open.len());
        for root in &kept.open {
            if keep(root) && !taken.iter().chain(&roots).any(|open| same_path(open, root)) {
                roots.push(root.clone());
            }
        }
        let mut set = Self { roots, active: 0 };
        if let Some(ix) = kept.active.as_deref().and_then(|active| set.position(active)) {
            set.active = ix;
        }
        set
    }

    /// The set as another window's projects are kept.
    pub fn window(&self) -> WindowProjects {
        WindowProjects { open: self.roots.clone(), active: self.active_root().map(Path::to_path_buf) }
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn len(&self) -> usize {
        self.roots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub fn active(&self) -> usize {
        self.active
    }

    /// The shown project's folder; `None` with no project open.
    pub fn active_root(&self) -> Option<&Path> {
        self.roots.get(self.active).map(PathBuf::as_path)
    }

    pub fn position(&self, root: &Path) -> Option<usize> {
        self.roots.iter().position(|open| same_path(open, root))
    }

    /// Open `root` after the others and show it, or show it when it is
    /// already open. Its index, and whether it was added.
    pub fn open(&mut self, root: PathBuf) -> (usize, bool) {
        if let Some(ix) = self.position(&root) {
            self.active = ix;
            return (ix, false);
        }
        self.roots.push(root);
        self.active = self.roots.len() - 1;
        (self.active, true)
    }

    /// Show project `ix`. False when there is no such project or it is
    /// already shown.
    pub fn activate(&mut self, ix: usize) -> bool {
        if ix >= self.roots.len() || ix == self.active {
            return false;
        }
        self.active = ix;
        true
    }

    /// Close project `ix`, the last one too (the set is then empty). A
    /// closed shown project hands over to its right-hand neighbour, else its
    /// left. The closed root.
    pub fn close(&mut self, ix: usize) -> Option<PathBuf> {
        if ix >= self.roots.len() {
            return None;
        }
        let root = self.roots.remove(ix);
        if self.roots.is_empty() {
            self.active = 0;
        } else if ix < self.active || (ix == self.active && ix == self.roots.len()) {
            self.active -= 1;
        }
        Some(root)
    }

    /// Project `ix` now lives in `root` (its host was switched).
    pub fn set_root(&mut self, ix: usize, root: PathBuf) {
        if let Some(slot) = self.roots.get_mut(ix) {
            *slot = root;
        }
    }

    /// Write the open projects and the shown one into `stored` (none open
    /// is kept too, so the next launch opens none).
    pub fn store(&self, stored: &mut ProjectsSettings) {
        stored.open = self.roots.clone();
        stored.active = self.active_root().map(Path::to_path_buf);
        stored.none_open = self.roots.is_empty();
    }
}

/// Put `path` first among the recent projects, opened at `now`.
pub fn touch_recent(recent: &mut Vec<RecentProject>, path: &Path, now: i64) {
    recent.retain(|project| !same_path(&project.path, path));
    recent.insert(0, RecentProject { path: path.to_path_buf(), opened: now });
    recent.truncate(MAX_RECENT);
}

/// The projects `open` were open until `now`: one closed (or left open at a
/// quit) reads "closed" from then, not from when it was opened. Their place
/// among the recent projects stays; one not listed yet comes first.
pub fn mark_open(recent: &mut Vec<RecentProject>, open: &[PathBuf], now: i64) {
    for root in open {
        match recent.iter_mut().find(|project| same_path(&project.path, root)) {
            Some(project) => project.opened = project.opened.max(now),
            None => recent.insert(0, RecentProject { path: root.clone(), opened: now }),
        }
    }
    recent.truncate(MAX_RECENT);
}

/// Spell every project folder of `stored` as `root_of` spells it (the
/// folder a symlink leads to: `/tmp/x` and `/private/tmp/x` are one
/// project), and keep a folder named twice that way once: the open
/// projects in pill order, the recent ones newest first, the pins in pin
/// order.
pub fn canonicalize(stored: &mut ProjectsSettings, root_of: impl Fn(&Path) -> PathBuf) {
    stored.open = unique(stored.open.iter().map(|root| root_of(root)));
    stored.active = stored.active.as_deref().map(&root_of);
    stored.pinned = unique(stored.pinned.iter().map(|pin| root_of(pin)));
    for window in &mut stored.windows {
        window.open = unique(window.open.iter().map(|root| root_of(root)));
        window.active = window.active.as_deref().map(&root_of);
    }
    let mut recent: Vec<RecentProject> =
        stored.recent.drain(..).map(|project| RecentProject { path: root_of(&project.path), ..project }).collect();
    recent.sort_by_key(|project| std::cmp::Reverse(project.opened));
    for project in recent {
        if !stored.recent.iter().any(|kept| same_path(&kept.path, &project.path)) {
            stored.recent.push(project);
        }
    }
}

/// `paths` without repeats, in order.
fn unique(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for path in paths {
        if !out.iter().any(|kept| same_path(kept, &path)) {
            out.push(path);
        }
    }
    out
}

/// Settings written before projects existed: the last folder is the one
/// open project and the first recent one. Once, the recent projects are
/// also seeded with every folder dove kept a layout for (`seed`, see
/// [`seed_from_layouts`]), so existing users start with their history.
pub fn migrate(stored: &mut ProjectsSettings, last_folder: Option<&Path>, now: i64, seed: impl FnOnce() -> Vec<RecentProject>) {
    if !stored.seeded {
        stored.seeded = true;
        let mut all: Vec<RecentProject> = stored.recent.drain(..).chain(seed()).collect();
        all.sort_by_key(|project| std::cmp::Reverse(project.opened));
        for project in all {
            if !stored.recent.iter().any(|kept| same_path(&kept.path, &project.path)) {
                stored.recent.push(project);
            }
        }
        stored.recent.truncate(MAX_RECENT);
    }
    let Some(last) = last_folder else { return };
    if stored.open.is_empty() && !stored.none_open {
        stored.open.push(last.to_path_buf());
        stored.active = Some(last.to_path_buf());
        touch_recent(&mut stored.recent, last, now);
    }
}

/// Path strings looked at per layout file, at most.
const SEED_PATHS: usize = 64;

/// The folders dove kept a layout for in `dir`, most recently saved first:
/// each layout file's folder is the ancestor of a path its panes saved (a
/// file, a terminal's or an agent's folder) whose layout file it is
/// (`file_for`, the name `settings::layout_path` gives it). Folders `keep`
/// rejects (gone, an unreachable host) are left out; at most
/// [`MAX_RECENT`].
pub fn seed_from_layouts(dir: &Path, file_for: impl Fn(&Path) -> PathBuf, keep: impl Fn(&Path) -> bool) -> Vec<RecentProject> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<RecentProject> = Vec::new();
    for entry in entries.flatten() {
        let file = entry.path();
        if file.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let opened = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_secs() as i64);
        let Some(root) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
            .and_then(|layout| layout_root(&layout, &file, &file_for))
        else {
            continue;
        };
        if keep(&root) && !found.iter().any(|project| same_path(&project.path, &root)) {
            found.push(RecentProject { path: root, opened });
        }
    }
    found.sort_by_key(|project| std::cmp::Reverse(project.opened));
    found.truncate(MAX_RECENT);
    found
}

/// The folder whose layout `layout` (read from `file`) is.
fn layout_root(layout: &serde_json::Value, file: &Path, file_for: &impl Fn(&Path) -> PathBuf) -> Option<PathBuf> {
    let name = file.file_name()?;
    let mut paths = Vec::new();
    collect_paths(layout, &mut paths);
    paths
        .into_iter()
        .take(SEED_PATHS)
        .find_map(|path| Path::new(&path).ancestors().find(|ancestor| file_for(ancestor).file_name() == Some(name)).map(Path::to_path_buf))
}

/// Every string in `value` that looks like an absolute path.
fn collect_paths(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) if looks_like_path(text) => out.push(text.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_paths(item, out)),
        serde_json::Value::Object(fields) => fields.values().for_each(|field| collect_paths(field, out)),
        _ => {}
    }
}

/// Whether `text` reads as a folder path to open: absolute (`C:\…`, `/…`,
/// `\\server\…` and `\\wsl$\…`), under home (`~`, `~/…`), or on an SSH
/// host (`dove-ssh:alias/…`).
pub fn looks_like_path(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || is_git_url(text) {
        return false;
    }
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    drive
        || text == "~"
        || text.starts_with("~/")
        || text.starts_with("~\\")
        || text.starts_with('/')
        || text.starts_with("\\\\")
        || text.starts_with(dove_remote::host::SSH_PATH_SCHEME)
}

/// "Roblox Warfare 2" → "RW", "SAP - Non Profit" → "SN", "kestrel" → "K",
/// "BL3.0" → "B": the first letters of the first two words that start with
/// a letter (or the name's first character).
pub fn initials(name: &str) -> String {
    let mut initials: String = name
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.'))
        .filter_map(|word| word.chars().next().filter(|c| c.is_alphabetic()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if initials.is_empty() {
        initials.extend(name.chars().next().into_iter().flat_map(char::to_uppercase));
    }
    initials
}

/// Which of the theme's avatar hues a project's tile takes: stable for its
/// name across launches.
pub fn hue(name: &str, hues: usize) -> usize {
    // FNV-1a: the same everywhere, unlike the std hasher. Its low bits mix
    // poorly (short names collide), so the slot comes from the high half.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.to_lowercase().bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    (hash >> 16) as usize % hues.max(1)
}

/// "just now", "5 min ago", "2 h ago", "yesterday", "3 days ago", "2 weeks
/// ago", "4 months ago": how long ago `then` was at `now` (Unix seconds).
pub fn ago(then: i64, now: i64) -> String {
    let secs = (now - then).max(0);
    const MIN: i64 = 60;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    match secs {
        s if s < MIN => "just now".into(),
        s if s < HOUR => format!("{} min ago", s / MIN),
        s if s < DAY => format!("{} h ago", s / HOUR),
        s if s < 2 * DAY => "yesterday".into(),
        s if s < 14 * DAY => format!("{} days ago", s / DAY),
        s if s < 60 * DAY => format!("{} weeks ago", s / (7 * DAY)),
        s => format!("{} months ago", s / (30 * DAY)),
    }
}

/// An event's age as the All projects cards print it: "now", "8s", "2m",
/// "3h", "2d".
pub fn short_ago(secs: u64) -> String {
    match secs {
        s if s < 5 => "now".into(),
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// The projects open here (with their index), then those open in other
/// windows (`elsewhere`), then the recent ones open in no window, each with
/// when it was last opened.
pub fn candidates(open: &[PathBuf], elsewhere: &[PathBuf], recent: &[RecentProject]) -> Vec<(PathBuf, Option<usize>, i64)> {
    let opened = |root: &Path| recent.iter().find(|project| same_path(&project.path, root)).map_or(i64::MAX, |project| project.opened);
    let mut out: Vec<(PathBuf, Option<usize>, i64)> =
        open.iter().enumerate().map(|(ix, root)| (root.clone(), Some(ix), opened(root))).collect();
    let listed = |out: &[(PathBuf, Option<usize>, i64)], root: &Path| out.iter().any(|(kept, _, _)| same_path(kept, root));
    for root in elsewhere {
        if !listed(&out, root) {
            out.push((root.clone(), None, opened(root)));
        }
    }
    for project in recent {
        if !listed(&out, &project.path) {
            out.push((project.path.clone(), None, project.opened));
        }
    }
    out
}

/// Whether `text` looks like something `git clone` takes: an http(s), ssh
/// or git URL, `user@host:path`, or `host/owner/repo` on a known forge.
pub fn is_git_url(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if ["https://", "http://", "ssh://", "git://", "git+ssh://"].iter().any(|scheme| lower.starts_with(scheme)) {
        return lower.split_once("://").is_some_and(|(_, rest)| rest.contains('/'));
    }
    // scp-like: git@github.com:owner/repo.git
    if let Some((user_host, path)) = text.split_once(':')
        && user_host.contains('@')
        && !user_host.contains('/')
        && !path.is_empty()
        && !path.starts_with('\\')
    {
        return true;
    }
    ["github.com/", "gitlab.com/", "bitbucket.org/", "codeberg.org/"]
        .iter()
        .any(|forge| lower.starts_with(forge) && lower[forge.len()..].contains('/'))
}

/// The URL to hand `git clone` for `text` (a bare `github.com/o/r` gets
/// `https://`).
pub fn clone_url(text: &str) -> String {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if ["github.com/", "gitlab.com/", "bitbucket.org/", "codeberg.org/"].iter().any(|forge| lower.starts_with(forge)) {
        format!("https://{text}")
    } else {
        text.to_string()
    }
}

/// The folder name `git clone` gives `url`: its last path segment without
/// `.git`.
pub fn repo_name(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches(['/', '\\']);
    let last = trimmed.rsplit(['/', ':', '\\']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty()).then(|| name.to_string())
}

/// One line of `git clone --progress`: "Receiving objects:  45% (450/1000)"
/// gives the phase and 0.45. Overall progress weights counting, receiving
/// and resolving as the bulk of a clone: receiving is most of it.
pub fn clone_progress(line: &str) -> Option<(String, f32)> {
    let line = line.trim().trim_start_matches("remote:").trim();
    let (phase, rest) = line.split_once(':')?;
    let percent: f32 = rest.trim().split('%').next()?.trim().parse().ok()?;
    let fraction = (percent / 100.).clamp(0., 1.);
    let (start, span) = match phase.trim() {
        "Enumerating objects" => (0., 0.02),
        "Counting objects" => (0.02, 0.03),
        "Compressing objects" => (0.05, 0.05),
        "Receiving objects" => (0.1, 0.75),
        "Resolving deltas" => (0.85, 0.1),
        "Updating files" | "Checking out files" => (0.95, 0.05),
        _ => return None,
    };
    Some((phase.trim().to_string(), start + span * fraction))
}

/// One row of the start screen's recent projects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartRow {
    pub path: PathBuf,
    /// When it was last opened; `None` for a pinned project no longer among
    /// the recent ones.
    pub opened: Option<i64>,
    pub pinned: bool,
}

/// The start screen's order: pinned projects first (in the order they were
/// pinned), then the others, latest first.
pub fn start_rows(recent: &[RecentProject], pinned: &[PathBuf]) -> Vec<StartRow> {
    let opened = |path: &Path| recent.iter().find(|project| same_path(&project.path, path)).map(|project| project.opened);
    let mut rows: Vec<StartRow> = pinned.iter().map(|path| StartRow { path: path.clone(), opened: opened(path), pinned: true }).collect();
    let mut rest: Vec<&RecentProject> = recent.iter().filter(|project| !pinned.iter().any(|pin| same_path(pin, &project.path))).collect();
    rest.sort_by_key(|project| std::cmp::Reverse(project.opened));
    rows.extend(rest.into_iter().map(|project| StartRow { path: project.path.clone(), opened: Some(project.opened), pinned: false }));
    rows
}

/// Pin `path` to the top, or unpin it.
pub fn toggle_pin(pinned: &mut Vec<PathBuf>, path: &Path) {
    match pinned.iter().position(|pin| same_path(pin, path)) {
        Some(ix) => {
            pinned.remove(ix);
        }
        None => pinned.push(path.to_path_buf()),
    }
}

/// What "Remove from recent" took out, for its Undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub path: PathBuf,
    pub recent: Option<(usize, RecentProject)>,
    pub pin: Option<usize>,
}

/// Take `path` out of the recent projects and the pins (the folder stays).
pub fn remove_recent(stored: &mut ProjectsSettings, path: &Path) -> Removed {
    let recent = stored.recent.iter().position(|project| same_path(&project.path, path)).map(|ix| (ix, stored.recent.remove(ix)));
    let pin = stored.pinned.iter().position(|pin| same_path(pin, path));
    if let Some(ix) = pin {
        stored.pinned.remove(ix);
    }
    Removed { path: path.to_path_buf(), recent, pin }
}

/// Undo [`remove_recent`]: the project back where it was.
pub fn restore_recent(stored: &mut ProjectsSettings, removed: &Removed) {
    if let Some((ix, project)) = &removed.recent
        && !stored.recent.iter().any(|known| same_path(&known.path, &project.path))
    {
        stored.recent.insert((*ix).min(stored.recent.len()), project.clone());
    }
    if let Some(ix) = removed.pin
        && !stored.pinned.iter().any(|pin| same_path(pin, &removed.path))
    {
        stored.pinned.insert(ix.min(stored.pinned.len()), removed.path.clone());
    }
}

/// Whether a project named `name` at `path` matches what was typed in
/// "Find a project": every word in its name or its folder.
pub fn matches_project(name: &str, path: &Path, query: &str) -> bool {
    let haystack = format!("{name} {}", path.display()).to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
}

/// What one line of `git clone --progress` says, read further than
/// [`clone_progress`]: how much came so far and how fast.
#[derive(Clone, Debug, PartialEq)]
pub struct CloneStats {
    pub phase: String,
    /// The clone as a whole, 0 to 1.
    pub progress: f32,
    /// "Receiving objects" only: bytes so far, bytes a second, and the share
    /// of the objects received.
    pub received: Option<u64>,
    pub rate: Option<u64>,
    pub receiving: Option<f32>,
}

/// [`clone_progress`] with the receiving phase's sizes:
/// "Receiving objects:  62% (620/1000), 114.00 MiB | 12.00 MiB/s".
pub fn clone_stats(line: &str) -> Option<CloneStats> {
    let (phase, progress) = clone_progress(line)?;
    let mut stats = CloneStats { phase, progress, received: None, rate: None, receiving: None };
    if stats.phase == "Receiving objects" {
        let rest = line.split_once(':').map_or("", |(_, rest)| rest);
        stats.receiving =
            rest.trim().split('%').next().and_then(|percent| percent.trim().parse::<f32>().ok()).map(|percent| percent / 100.);
        if let Some((_, sizes)) = rest.split_once("),") {
            let mut parts = sizes.split('|');
            stats.received = parts.next().and_then(parse_size);
            stats.rate = parts.next().and_then(|rate| parse_size(rate.trim().trim_end_matches(", done.").trim_end_matches("/s")));
        }
    }
    Some(stats)
}

/// Whether a window (`this`, `active` when it is the one in front) names
/// its shown project in `PaneDeps`, the project the task lists follow and
/// new tasks start in: when it is in front, or no window is (dove is
/// behind another app). A window behind another that opens or switches a
/// project (a clone ending there) leaves `PaneDeps` to the one in front.
pub fn takes_deps<W: PartialEq>(active: bool, front: Option<W>, this: W) -> bool {
    active || front.is_none_or(|front| front == this)
}

/// The file ids of `git ls-tree -r` output, one a line: what a partial
/// clone fetches before its checkout (submodules' commits left out).
pub fn tree_blobs(listing: &str) -> String {
    let mut ids = String::new();
    for line in listing.lines() {
        let mut fields = line.split('\t').next().unwrap_or("").split_whitespace();
        if let (Some(_mode), Some("blob"), Some(id)) = (fields.next(), fields.next(), fields.next()) {
            ids.push_str(id);
            ids.push('\n');
        }
    }
    ids
}

/// "114.00 MiB" → bytes.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim().trim_end_matches(',');
    let (number, unit) = text.split_once(char::is_whitespace)?;
    let number: f64 = number.trim().parse().ok()?;
    let scale = match unit.trim() {
        "bytes" | "B" => 1.,
        "KiB" => 1024.,
        "MiB" => 1024. * 1024.,
        "GiB" => 1024. * 1024. * 1024.,
        _ => return None,
    };
    Some((number * scale) as u64)
}

/// Bytes as the clone says them: "184 MB", "820 KB", "1.4 GB".
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.;
    let bytes = bytes as f64;
    if bytes >= KB * KB * KB {
        format!("{:.1} GB", bytes / (KB * KB * KB))
    } else if bytes >= KB * KB {
        format!("{:.0} MB", bytes / (KB * KB))
    } else {
        format!("{:.0} KB", (bytes / KB).max(1.))
    }
}

/// What a clone phase is called on screen.
pub fn phase_label(phase: &str) -> &'static str {
    match phase {
        "Enumerating objects" | "Counting objects" | "Compressing objects" => "Asking for files",
        "Receiving objects" => "Getting files",
        "Resolving deltas" => "Unpacking",
        _ => "Writing files",
    }
}

/// "114 MB of 184 MB · 12 MB/s" and "about 10 s left", from how much came
/// so far, the share of objects that is, and the rate.
pub fn clone_amounts(received: u64, receiving: f32, rate: Option<u64>) -> (String, Option<String>) {
    let total = (receiving > 0.01).then(|| (received as f64 / f64::from(receiving)) as u64).filter(|total| *total >= received);
    let mut amounts = match total {
        Some(total) => format!("{} of {}", human_size(received), human_size(total)),
        None => human_size(received),
    };
    if let Some(rate) = rate.filter(|rate| *rate > 0) {
        amounts.push_str(&format!(" · {}/s", human_size(rate)));
    }
    let left = total.zip(rate.filter(|rate| *rate > 0)).map(|(total, rate)| {
        let secs = (total.saturating_sub(received) / rate).max(1);
        if secs < 60 { format!("about {secs} s left") } else { format!("about {} min left", secs.div_ceil(60)) }
    });
    (amounts, left)
}

/// Why a clone failed, from what git said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloneFailure {
    /// Private, not signed in, or the link is wrong.
    NoAccess,
    /// The host can't be reached (offline, or a wrong host).
    Unreachable(String),
    /// The folder is already there.
    Exists,
    Other,
}

/// Read git's stderr for why the clone failed.
pub fn classify_failure(stderr: &str) -> CloneFailure {
    let lower = stderr.to_lowercase();
    if lower.contains("already exists and is not an empty directory") {
        CloneFailure::Exists
    } else if lower.contains("could not resolve host")
        || lower.contains("failed to connect")
        || lower.contains("could not connect")
        || lower.contains("timed out")
    {
        let host = lower
            .split("could not resolve host:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .map(str::to_string)
            .or_else(|| {
                stderr
                    .split(['\'', ' ', '\n'])
                    .find_map(|word| word.strip_prefix("https://").or_else(|| word.strip_prefix("http://")))
                    .map(|rest| rest.split('/').next().unwrap_or(rest).to_string())
            })
            .unwrap_or_default();
        CloneFailure::Unreachable(host)
    } else if [
        "repository not found",
        "authentication failed",
        "could not read username",
        "permission denied",
        "access denied",
        "terminal prompts disabled",
        "does not appear to be a git repository",
        "403",
        "401",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
    {
        CloneFailure::NoAccess
    } else {
        CloneFailure::Other
    }
}

/// The SSH link of an https link on a known forge:
/// `https://github.com/acme/billing` → `git@github.com:acme/billing.git`.
pub fn ssh_link(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("https://").or_else(|| url.trim().strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let path = path.trim_end_matches('/');
    if !["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"].contains(&host)
        || path.split('/').filter(|part| !part.is_empty()).count() < 2
    {
        return None;
    }
    let path = path.strip_suffix(".git").unwrap_or(path);
    Some(format!("git@{host}:{path}.git"))
}

/// `owner/repo` of a GitHub link (https or SSH), for `gh repo view`.
pub fn github_slug(url: &str) -> Option<String> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.strip_prefix("github.com/"))
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let mut parts = path.trim_end_matches('/').split('/');
    let owner = parts.next().filter(|owner| !owner.is_empty())?;
    let repo = parts.next().map(|repo| repo.strip_suffix(".git").unwrap_or(repo)).filter(|repo| !repo.is_empty())?;
    Some(format!("{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings no gpui here, but keep the built-in test macro
    // explicit like the other modules do.
    use core::prelude::v1::test;

    fn p(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    fn stored(open: &[&str], active: Option<&str>) -> ProjectsSettings {
        ProjectsSettings { open: open.iter().map(|path| p(path)).collect(), active: active.map(p), ..ProjectsSettings::default() }
    }

    #[test]
    fn restore_keeps_the_stored_projects_and_the_shown_one() {
        let set = OpenSet::restore(
            &stored(&["/code/kestrel", "/code/comity", "/code/sigma"], Some("/code/comity")),
            Some(Path::new("/code/kestrel")),
            None,
            p("/cwd"),
            |_| true,
        );
        assert_eq!(set.roots(), &[p("/code/kestrel"), p("/code/comity"), p("/code/sigma")]);
        assert_eq!(set.active(), 1);
    }

    #[test]
    fn restore_drops_missing_and_duplicate_folders() {
        let set = OpenSet::restore(
            &stored(&["/code/gone", "/code/kestrel", "/code/kestrel"], Some("/code/gone")),
            None,
            None,
            p("/cwd"),
            |root| root != Path::new("/code/gone"),
        );
        assert_eq!(set.roots(), &[p("/code/kestrel")]);
        assert_eq!(set.active(), 0);
    }

    #[test]
    fn restore_migrates_the_last_folder_then_falls_back() {
        let set = OpenSet::restore(&ProjectsSettings::default(), Some(Path::new("/code/old")), None, p("/cwd"), |_| true);
        assert_eq!(set.roots(), &[p("/code/old")]);
        let set = OpenSet::restore(&ProjectsSettings::default(), None, None, p("/cwd"), |_| true);
        assert_eq!(set.roots(), &[p("/cwd")]);
    }

    #[test]
    fn a_folder_on_the_command_line_is_opened_and_shown() {
        let base = stored(&["/code/kestrel", "/code/comity"], Some("/code/kestrel"));
        let set = OpenSet::restore(&base, None, Some(p("/code/new")), p("/cwd"), |_| true);
        assert_eq!(set.roots(), &[p("/code/kestrel"), p("/code/comity"), p("/code/new")]);
        assert_eq!(set.active(), 2);
        let set = OpenSet::restore(&base, None, Some(p("/code/comity")), p("/cwd"), |_| true);
        assert_eq!(set.len(), 2);
        assert_eq!(set.active(), 1);
        let set = OpenSet::restore(&ProjectsSettings::default(), None, Some(p("/code/new")), p("/cwd"), |_| true);
        assert_eq!(set.roots(), &[p("/code/new")]);
    }

    #[test]
    fn opening_switches_to_an_open_project_instead_of_adding_it() {
        let mut set = OpenSet::new(p("/code/kestrel"));
        assert_eq!(set.open(p("/code/comity")), (1, true));
        assert_eq!(set.active(), 1);
        assert_eq!(set.open(p("/code/kestrel")), (0, false));
        assert_eq!(set.active(), 0);
        assert!(set.activate(1));
        assert!(!set.activate(1), "already shown");
        assert!(!set.activate(7), "no such project");
    }

    #[test]
    fn closing_keeps_the_right_project_shown() {
        let mut set = OpenSet::new(p("/a"));
        set.open(p("/b"));
        set.open(p("/c"));
        set.open(p("/d"));
        // Shown: d (3). Closing an earlier one keeps d shown.
        assert_eq!(set.close(0), Some(p("/a")));
        assert_eq!(set.active_root(), Some(Path::new("/d")));
        // Closing the shown last one hands over to its left.
        assert_eq!(set.close(2), Some(p("/d")));
        assert_eq!(set.active_root(), Some(Path::new("/c")));
        // Closing a shown middle one hands over to its right.
        set.activate(0);
        assert_eq!(set.close(0), Some(p("/b")));
        assert_eq!(set.active_root(), Some(Path::new("/c")));
        // The last one closes too: no project is left.
        assert_eq!(set.close(0), Some(p("/c")));
        assert!(set.is_empty());
        assert_eq!(set.active_root(), None);
        assert_eq!(set.close(0), None);
    }

    #[test]
    fn closing_the_last_project_leaves_none_and_opening_from_none_works() {
        let mut set = OpenSet::new(p("/code/kestrel"));
        assert_eq!(set.close(0), Some(p("/code/kestrel")));
        assert_eq!(set, OpenSet::empty());
        assert!(!set.activate(0), "nothing to show");
        assert_eq!(set.open(p("/code/comity")), (0, true));
        assert_eq!(set.roots(), &[p("/code/comity")]);
        assert_eq!(set.active_root(), Some(Path::new("/code/comity")));
    }

    #[test]
    fn none_open_round_trips_and_restores_none() {
        let mut stored = stored_with_recent(&["/code/kestrel"], 40);
        OpenSet::empty().store(&mut stored);
        assert!(stored.open.is_empty());
        assert_eq!(stored.active, None);
        assert!(stored.none_open);
        let json = serde_json::to_string(&stored).unwrap();
        let back: ProjectsSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, stored);
        // Neither the last folder nor the current directory comes back,
        // and the migration of the last folder leaves it alone.
        let mut migrated = back.clone();
        migrate(&mut migrated, Some(Path::new("/code/old")), 50, Vec::new);
        assert!(migrated.open.is_empty());
        let set = OpenSet::restore(&migrated, Some(Path::new("/code/old")), None, p("/cwd"), |_| true);
        assert!(set.is_empty());
        // The recent projects stay for the Projects sheet.
        assert_eq!(back.recent[0].path, p("/code/kestrel"));
        // A folder given on the command line opens.
        let set = OpenSet::restore(&back, Some(Path::new("/code/old")), Some(p("/code/new")), p("/cwd"), |_| true);
        assert_eq!(set.roots(), &[p("/code/new")]);
        // Opening a folder afterwards stores it as before.
        let mut set = OpenSet::empty();
        set.open(p("/code/comity"));
        let mut again = back.clone();
        set.store(&mut again);
        assert!(!again.none_open);
        assert_eq!(OpenSet::restore(&again, None, None, p("/cwd"), |_| true), set);
    }

    #[test]
    fn the_set_round_trips_through_settings_json() {
        let mut set = OpenSet::new(p("/code/kestrel"));
        set.open(p("/code/comity"));
        set.activate(0);
        let mut settings = ProjectsSettings::default();
        set.store(&mut settings);
        touch_recent(&mut settings.recent, Path::new("/code/comity"), 100);
        settings.view = DashboardView::Grid;
        let json = serde_json::to_string(&settings).unwrap();
        let back: ProjectsSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, settings);
        let restored = OpenSet::restore(&back, None, None, p("/cwd"), |_| true);
        assert_eq!(restored, set);
    }

    #[test]
    fn old_and_partial_settings_load() {
        let back: ProjectsSettings = serde_json::from_str(r#"{"open": ["/x"]}"#).unwrap();
        assert_eq!(back.open, vec![p("/x")]);
        assert_eq!(back.view, DashboardView::Live);
        let mut migrated = ProjectsSettings::default();
        migrate(&mut migrated, Some(Path::new("/code/old")), 50, Vec::new);
        assert_eq!(migrated.open, vec![p("/code/old")]);
        assert_eq!(migrated.active, Some(p("/code/old")));
        assert_eq!(migrated.recent, vec![RecentProject { path: p("/code/old"), opened: 50 }]);
        // Never over projects already stored.
        let mut kept = stored(&["/code/kestrel"], None);
        migrate(&mut kept, Some(Path::new("/code/old")), 50, Vec::new);
        assert_eq!(kept.open, vec![p("/code/kestrel")]);
    }

    #[test]
    fn migration_seeds_recents_once_after_the_last_folder() {
        let seed = || vec![RecentProject { path: p("/code/b"), opened: 20 }, RecentProject { path: p("/code/old"), opened: 10 }];
        let mut stored = ProjectsSettings::default();
        migrate(&mut stored, Some(Path::new("/code/old")), 50, seed);
        let order: Vec<_> = stored.recent.iter().map(|project| project.path.clone()).collect();
        assert_eq!(order, vec![p("/code/old"), p("/code/b")]);
        assert!(stored.seeded);
        // Never again, also for settings migrated before seeding existed.
        migrate(&mut stored, Some(Path::new("/code/old")), 60, || panic!("seeded twice"));
        let mut early = stored_with_recent(&["/code/kestrel"], 40);
        migrate(&mut early, None, 60, seed);
        let order: Vec<_> = early.recent.iter().map(|project| project.path.clone()).collect();
        assert_eq!(order, vec![p("/code/kestrel"), p("/code/b"), p("/code/old")]);
    }

    fn stored_with_recent(open: &[&str], opened: i64) -> ProjectsSettings {
        let mut stored = stored(open, open.first().copied());
        for path in open {
            touch_recent(&mut stored.recent, Path::new(path), opened);
        }
        stored
    }

    #[test]
    fn layouts_seed_recents_newest_first_without_missing_folders() {
        let base = std::env::temp_dir().join(format!("dove-seed-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let layouts = base.join("layouts");
        std::fs::create_dir_all(&layouts).unwrap();
        let (alpha, beta, gone) = (base.join("alpha"), base.join("beta"), base.join("gone"));
        std::fs::create_dir_all(alpha.join("src")).unwrap();
        std::fs::create_dir_all(&beta).unwrap();
        let file_for = |root: &Path| {
            let name: String = root.to_string_lossy().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
            layouts.join(format!("{name}.json"))
        };
        let write = |root: &Path, saved: &Path, age_secs: u64| {
            let file = file_for(root);
            let layout = serde_json::json!({
                "version": 1,
                "center": { "children": [ { "info": { "panel": { "path": saved, "rendered": false } } } ] }
            });
            std::fs::write(&file, layout.to_string()).unwrap();
            let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
            std::fs::File::options().write(true).open(&file).unwrap().set_modified(when).unwrap();
        };
        // A file pane deep inside alpha, saved an hour ago.
        write(&alpha, &alpha.join("src").join("main.rs"), 3600);
        // A terminal in beta, saved a minute ago.
        write(&beta, &beta, 60);
        // A folder that is gone.
        write(&gone, &gone.join("x.rs"), 10);
        // A layout whose paths belong to no folder of its name, and a stray file.
        std::fs::write(layouts.join("orphan.json"), r#"{"panel": {"path": "C:\\elsewhere\\a.rs"}}"#).unwrap();
        std::fs::write(layouts.join("notes.txt"), alpha.to_string_lossy().as_bytes()).unwrap();

        let seeded = seed_from_layouts(&layouts, file_for, |root| root.is_dir());
        let order: Vec<_> = seeded.iter().map(|project| project.path.clone()).collect();
        assert_eq!(order, vec![beta.clone(), alpha.clone()]);
        assert!(seeded[0].opened > seeded[1].opened);
        assert!(seed_from_layouts(&base.join("none"), |root: &Path| root.to_path_buf(), |_| true).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn typed_paths_are_recognised() {
        assert!(looks_like_path(r"C:\Users\dev\code\kestrel-demo"));
        assert!(looks_like_path("c:/code"));
        assert!(looks_like_path("~/code/x"));
        assert!(looks_like_path("~"));
        assert!(looks_like_path(r"\\wsl$\Ubuntu\home\me"));
        assert!(looks_like_path("/home/me/code"));
        assert!(looks_like_path("dove-ssh:build-box/home/can"));
        assert!(!looks_like_path("kestrel"));
        assert!(!looks_like_path("rob"));
        assert!(!looks_like_path("https://github.com/o/r.git"));
        assert!(!looks_like_path("C:"));
    }

    /// The windows open at a quit come back on their projects (K5: three
    /// windows came back as one): those still there, none open twice.
    #[test]
    fn another_windows_projects_come_back_once_each() {
        let kept = WindowProjects {
            open: vec![PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("/gone"), PathBuf::from("/c")],
            active: Some(PathBuf::from("/c")),
        };
        let set = OpenSet::of_window(&kept, &[PathBuf::from("/a")], |root| root != Path::new("/gone"));
        assert_eq!(set.roots(), [PathBuf::from("/b"), PathBuf::from("/c")], "not /a, open in the main window; not one gone");
        assert_eq!(set.active_root(), Some(Path::new("/c")));
        assert_eq!(
            set.window(),
            WindowProjects { open: vec![PathBuf::from("/b"), PathBuf::from("/c")], active: Some(PathBuf::from("/c")) }
        );
        let all = [PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("/c")];
        assert!(OpenSet::of_window(&kept, &all, |root| root != Path::new("/gone")).is_empty(), "nothing left to open");
        let old: ProjectsSettings = serde_json::from_str(r#"{"open":["/a"],"active":"/a"}"#).unwrap();
        assert!(old.windows.is_empty(), "settings from before windows were kept");
    }

    /// A project left open at a quit reads "closed" from the quit, not from
    /// when it was opened (K5: "closed 16m ago" for a project closed a
    /// minute before).
    #[test]
    fn open_projects_are_open_until_now() {
        let mut recent = Vec::new();
        touch_recent(&mut recent, Path::new("/a"), 100);
        touch_recent(&mut recent, Path::new("/b"), 200);
        mark_open(&mut recent, &[PathBuf::from("/a"), PathBuf::from("/c")], 1_000);
        let opened: Vec<(&Path, i64)> = recent.iter().map(|project| (project.path.as_path(), project.opened)).collect();
        assert_eq!(opened, [(Path::new("/c"), 1_000), (Path::new("/b"), 200), (Path::new("/a"), 1_000)]);
        mark_open(&mut recent, &[PathBuf::from("/a")], 500);
        assert_eq!(recent[2].opened, 1_000, "never earlier than it was last seen");
    }

    #[test]
    fn recent_projects_are_most_recent_first_without_repeats() {
        let mut recent = Vec::new();
        touch_recent(&mut recent, Path::new("/a"), 1);
        touch_recent(&mut recent, Path::new("/b"), 2);
        touch_recent(&mut recent, Path::new("/c"), 3);
        touch_recent(&mut recent, Path::new("/a"), 4);
        let order: Vec<_> = recent.iter().map(|project| project.path.clone()).collect();
        assert_eq!(order, vec![p("/a"), p("/c"), p("/b")]);
        assert_eq!(recent[0].opened, 4);
        for n in 0..(MAX_RECENT as i64 + 5) {
            touch_recent(&mut recent, &p(&format!("/p{n}")), 10 + n);
        }
        assert_eq!(recent.len(), MAX_RECENT);
        assert_eq!(recent[0].path, p(&format!("/p{}", MAX_RECENT + 4)));
    }

    #[test]
    fn a_folder_named_through_a_symlink_is_one_project() {
        // macOS: /tmp leads to /private/tmp.
        let root_of = |path: &Path| match path.strip_prefix("/tmp") {
            Ok(rest) => Path::new("/private/tmp").join(rest),
            Err(_) => path.to_path_buf(),
        };
        let mut stored = ProjectsSettings {
            open: vec![p("/tmp/alpha"), p("/code/beta"), p("/private/tmp/alpha")],
            active: Some(p("/tmp/alpha")),
            recent: vec![
                RecentProject { path: p("/private/tmp/alpha"), opened: 5 },
                RecentProject { path: p("/code/beta"), opened: 7 },
                RecentProject { path: p("/tmp/alpha"), opened: 9 },
            ],
            pinned: vec![p("/tmp/alpha"), p("/private/tmp/alpha")],
            ..ProjectsSettings::default()
        };
        canonicalize(&mut stored, root_of);
        assert_eq!(stored.open, vec![p("/private/tmp/alpha"), p("/code/beta")]);
        assert_eq!(stored.active, Some(p("/private/tmp/alpha")));
        assert_eq!(
            stored.recent,
            vec![RecentProject { path: p("/private/tmp/alpha"), opened: 9 }, RecentProject { path: p("/code/beta"), opened: 7 }],
            "kept once, as last opened under either name"
        );
        assert_eq!(stored.pinned, vec![p("/private/tmp/alpha")]);
        // Open, it is no recent project besides.
        let rows = candidates(&stored.open, &[], &stored.recent);
        assert_eq!(
            rows.iter().map(|(root, open, _)| (root.clone(), *open)).collect::<Vec<_>>(),
            vec![(p("/private/tmp/alpha"), Some(0)), (p("/code/beta"), Some(1))]
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_compare_without_case() {
        let mut recent = Vec::new();
        touch_recent(&mut recent, Path::new(r"C:\Code\Kestrel"), 1);
        touch_recent(&mut recent, Path::new(r"c:\code\kestrel"), 2);
        assert_eq!(recent.len(), 1);
    }

    #[test]
    fn candidates_list_open_projects_then_other_recents() {
        let open = vec![p("/k"), p("/c")];
        let recent = vec![
            RecentProject { path: p("/c"), opened: 9 },
            RecentProject { path: p("/old"), opened: 5 },
            RecentProject { path: p("/k"), opened: 3 },
            RecentProject { path: p("/there"), opened: 2 },
        ];
        let list = candidates(&open, &[], &recent);
        assert_eq!(list, vec![(p("/k"), Some(0), 3), (p("/c"), Some(1), 9), (p("/old"), None, 5), (p("/there"), None, 2)]);
        // Open in another window: after this window's, before the recent
        // ones, listed once.
        let list = candidates(&open, &[p("/there"), p("/new"), p("/k")], &recent);
        assert_eq!(
            list,
            vec![(p("/k"), Some(0), 3), (p("/c"), Some(1), 9), (p("/there"), None, 2), (p("/new"), None, i64::MAX), (p("/old"), None, 5)]
        );
    }

    #[test]
    fn initials_and_hues() {
        assert_eq!(initials("Roblox Warfare 2"), "RW");
        assert_eq!(initials("SAP - Non Profit"), "SN");
        assert_eq!(initials("kestrel"), "K");
        assert_eq!(initials("BL3.0"), "B");
        assert_eq!(initials("upper valley"), "UV");
        assert_eq!(initials("_"), "_");
        assert_eq!(hue("kestrel", 8), hue("Kestrel", 8));
        assert!(hue("anything", 8) < 8);
        // The design's projects take different tiles (frame 7235).
        let slots: std::collections::HashSet<usize> =
            ["dove", "blog", "sp-site", "new", "aracari"].iter().map(|name| hue(name, 8)).collect();
        assert_eq!(slots.len(), 5);
    }

    #[test]
    fn ages_read_like_the_frames() {
        assert_eq!(ago(100, 110), "just now");
        assert_eq!(ago(0, 7_200), "2 h ago");
        assert_eq!(ago(0, 30 * 3600), "yesterday");
        assert_eq!(ago(0, 3 * 86_400), "3 days ago");
        assert_eq!(short_ago(2), "now");
        assert_eq!(short_ago(41), "41s");
        assert_eq!(short_ago(130), "2m");
    }

    #[test]
    fn git_urls_and_clone_progress() {
        assert!(is_git_url("https://github.com/zed-industries/zed.git"));
        assert!(is_git_url("git@github.com:owner/repo.git"));
        assert!(is_git_url("github.com/owner/repo"));
        assert!(is_git_url("ssh://git@host/repo"));
        assert!(!is_git_url("kestrel"));
        assert!(!is_git_url(r"C:\code\kestrel"));
        assert!(!is_git_url("https://"));
        assert_eq!(clone_url("github.com/o/r"), "https://github.com/o/r");
        assert_eq!(repo_name("https://github.com/o/repo.git").as_deref(), Some("repo"));
        assert_eq!(repo_name("git@github.com:o/repo").as_deref(), Some("repo"));
        assert_eq!(repo_name("https://github.com/o/repo/").as_deref(), Some("repo"));
        let (phase, progress) = clone_progress("Receiving objects:  40% (400/1000), 1.2 MiB | 3 MiB/s").unwrap();
        assert_eq!(phase, "Receiving objects");
        assert!((progress - 0.4).abs() < 1e-6);
        assert!(clone_progress("remote: Counting objects: 100% (5/5), done.").is_some());
        assert!(clone_progress("Cloning into 'repo'...").is_none());
    }

    #[test]
    fn pinned_projects_come_first_then_the_latest() {
        let recent = vec![
            RecentProject { path: p("/c"), opened: 9 },
            RecentProject { path: p("/old"), opened: 5 },
            RecentProject { path: p("/k"), opened: 30 },
        ];
        let pinned = vec![p("/old"), p("/gone")];
        let rows = start_rows(&recent, &pinned);
        let order: Vec<&Path> = rows.iter().map(|row| row.path.as_path()).collect();
        assert_eq!(order, [Path::new("/old"), Path::new("/gone"), Path::new("/k"), Path::new("/c")]);
        assert_eq!((rows[0].opened, rows[0].pinned), (Some(5), true));
        assert_eq!(rows[1].opened, None, "a pin outlives the recent list");
        let mut pins = pinned.clone();
        toggle_pin(&mut pins, Path::new("/old"));
        assert_eq!(pins, vec![p("/gone")]);
        toggle_pin(&mut pins, Path::new("/k"));
        assert_eq!(pins, vec![p("/gone"), p("/k")]);
    }

    #[test]
    fn removing_from_recent_undoes_to_the_same_place() {
        let mut stored = ProjectsSettings {
            recent: vec![
                RecentProject { path: p("/a"), opened: 3 },
                RecentProject { path: p("/b"), opened: 2 },
                RecentProject { path: p("/c"), opened: 1 },
            ],
            pinned: vec![p("/x"), p("/b")],
            ..ProjectsSettings::default()
        };
        let before = stored.clone();
        let removed = remove_recent(&mut stored, Path::new("/b"));
        assert_eq!(stored.recent.len(), 2);
        assert_eq!(stored.pinned, vec![p("/x")]);
        restore_recent(&mut stored, &removed);
        assert_eq!(stored, before);
        // Undo twice doesn't add it twice.
        restore_recent(&mut stored, &removed);
        assert_eq!(stored, before);
    }

    #[test]
    fn finding_a_project_matches_names_and_folders() {
        assert!(matches_project("sp-site", Path::new("/code/sp-site"), "site"));
        assert!(matches_project("docs", Path::new("/code/docs-site"), "SITE"));
        assert!(matches_project("blog", Path::new("/home/me/code/blog"), "code blog"));
        assert!(!matches_project("blog", Path::new("/code/blog"), "site"));
    }

    #[test]
    fn clone_lines_give_sizes_speed_and_time_left() {
        let stats = clone_stats("Receiving objects:  62% (620/1000), 114.00 MiB | 12.00 MiB/s").unwrap();
        assert_eq!(stats.received, Some(114 * 1024 * 1024));
        assert_eq!(stats.rate, Some(12 * 1024 * 1024));
        assert_eq!(stats.receiving, Some(0.62));
        let (amounts, left) = clone_amounts(stats.received.unwrap(), 0.62, stats.rate);
        assert_eq!(amounts, "114 MB of 184 MB · 12 MB/s");
        assert_eq!(left.as_deref(), Some("about 5 s left"));
        let resolving = clone_stats("Resolving deltas:  50% (5/10)").unwrap();
        assert_eq!((resolving.received, phase_label(&resolving.phase)), (None, "Unpacking"));
        assert_eq!(parse_size("820.50 KiB"), Some(840_192));
        assert_eq!(human_size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
        // Nothing to divide by yet: no total, no time left.
        assert_eq!(clone_amounts(2048, 0., None), ("2 KB".to_string(), None));
        // The last line ends with ", done.".
        let done = clone_stats("Receiving objects: 100% (1000/1000), 184.00 MiB | 12.00 MiB/s, done.").unwrap();
        assert_eq!((done.received, done.rate), (Some(184 * 1024 * 1024), Some(12 * 1024 * 1024)));
    }

    #[test]
    fn a_partial_clone_fetches_the_files_of_its_tree() {
        let listing = "100644 blob 1111111111111111111111111111111111111111\tREADME.md\n\
                       160000 commit 2222222222222222222222222222222222222222\tvendor/lib\n\
                       100755 blob 3333333333333333333333333333333333333333\tdir/run me.sh\n";
        assert_eq!(tree_blobs(listing), "1111111111111111111111111111111111111111\n3333333333333333333333333333333333333333\n");
        assert_eq!(tree_blobs(""), "");
    }

    #[test]
    fn clone_failures_read_like_git_said_them() {
        let no_access = "remote: Repository not found.\nfatal: Authentication failed for 'https://github.com/acme/billing/'";
        assert_eq!(classify_failure(no_access), CloneFailure::NoAccess);
        assert_eq!(
            classify_failure("fatal: could not read Username for 'https://github.com': terminal prompts disabled"),
            CloneFailure::NoAccess
        );
        assert_eq!(
            classify_failure("fatal: unable to access 'https://github.com/a/b/': Could not resolve host: github.com"),
            CloneFailure::Unreachable("github.com".into())
        );
        assert_eq!(classify_failure("fatal: destination path 'dove' already exists and is not an empty directory."), CloneFailure::Exists);
        assert_eq!(classify_failure("fatal: early EOF"), CloneFailure::Other);
        assert_eq!(ssh_link("https://github.com/acme/billing").as_deref(), Some("git@github.com:acme/billing.git"));
        assert_eq!(ssh_link("https://github.com/acme/billing.git/").as_deref(), Some("git@github.com:acme/billing.git"));
        assert_eq!(ssh_link("https://example.com/a/b"), None);
        assert_eq!(github_slug("https://github.com/dove-ide/dove").as_deref(), Some("dove-ide/dove"));
        assert_eq!(github_slug("git@github.com:dove-ide/dove.git").as_deref(), Some("dove-ide/dove"));
        assert_eq!(github_slug("https://gitlab.com/a/b"), None);
    }

    #[test]
    fn only_the_window_in_front_names_the_project_new_tasks_start_in() {
        assert!(takes_deps(true, Some(1), 1), "the window in front");
        assert!(!takes_deps(false, Some(1), 2), "a window behind it, where a clone just opened");
        assert!(takes_deps(false, None, 2), "dove is behind another app");
        assert!(takes_deps(false, Some(2), 2), "in front, before its activation is heard");
    }

    #[test]
    fn insert_inactive_preserves_active_project_and_pill_order() {
        let mut set = OpenSet::new(PathBuf::from("/p/active"));
        assert_eq!(set.insert_inactive(0, PathBuf::from("/p/first")), (0, true));
        assert_eq!(set.active(), 1);
        assert_eq!(set.active_root(), Some(Path::new("/p/active")));
        assert_eq!(set.insert_inactive(2, PathBuf::from("/p/last")), (2, true));
        assert_eq!(set.active(), 1);
        assert_eq!(set.roots(), &[PathBuf::from("/p/first"), PathBuf::from("/p/active"), PathBuf::from("/p/last")]);
        // Duplicate insert returns the existing index with `inserted = false` and leaves order/active untouched.
        assert_eq!(set.insert_inactive(0, PathBuf::from("/p/last")), (2, false));
        assert_eq!(set.active(), 1);
        assert_eq!(set.len(), 3);
    }
}
