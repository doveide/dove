//! Where guards come from (packs, project and personal files, flows) and
//! the user's settings for them: `guards` in
//! `agent_dir/config.json`:
//!
//! ```json
//! "guards": {
//!   "enabled": true,
//!   "pauseMode": "auto_continue",
//!   "pauseTimeoutSecs": 30,
//!   "off": ["builtin/reread"],
//!   "on": ["draft-guard"],
//!   "packs": { "deepseek": false },
//!   "thresholds": { "builtin/same-call": 4 },
//!   "judgeModel": "@smol",
//!   "learn": true,
//!   "learnModel": "@smol",
//!   "teamAskFirst": false
//! }
//! ```

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, bail};
use dove_agent_model::{Detector, GuardId, GuardOrigin, GuardPauseMode, GuardProblem, GuardResponse, GuardSource};
use dove_flow::GuardRef;
use serde_json::{Map, Value};

/// How long a paused guard waits before continuing on its own by default.
pub const DEFAULT_PAUSE_TIMEOUT_SECS: u32 = 30;

use super::{
    packs::{PACKS, builtin_guards},
    spec::{Guard, parse_guard, problem},
};

/// The user's guard settings.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GuardSettings {
    /// Guards at all (on unless `false`).
    pub enabled: bool,
    /// What happens when a guard reaches its `Pause` rung.
    pub pause_mode: GuardPauseMode,
    /// Seconds to wait before auto-continuing in [`GuardPauseMode::AutoContinue`].
    pub pause_timeout_secs: u32,
    pub off: HashSet<String>,
    pub on: HashSet<String>,
    pub packs: HashMap<String, bool>,
    pub thresholds: HashMap<String, u32>,
    /// The judge's model selector (else each guard's, else `@smol`).
    pub judge_model: Option<String>,
    /// Draft guards from the user's corrections (on unless `false`).
    pub learn: bool,
    /// The drafter's model selector (else `@smol`).
    pub learn_model: Option<String>,
    /// Live Share: an edit that would conflict with a teammate's change
    /// pauses for the user instead of sending the agent to coordinate
    /// (`teamAskFirst`, off unless `true`).
    pub team_ask_first: bool,
}

impl Default for GuardSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            pause_mode: GuardPauseMode::AutoContinue,
            pause_timeout_secs: DEFAULT_PAUSE_TIMEOUT_SECS,
            off: HashSet::new(),
            on: HashSet::new(),
            packs: HashMap::new(),
            thresholds: HashMap::new(),
            judge_model: None,
            learn: true,
            learn_model: None,
            team_ask_first: false,
        }
    }
}

impl GuardSettings {
    pub fn from_config(config: Option<&Value>) -> Self {
        let mut settings = Self::default();
        let Some(guards) = config.and_then(|config| config.get("guards")) else { return settings };
        if let Some(on) = guards.get("enabled").and_then(Value::as_bool) {
            settings.enabled = on;
        }
        if let Some(mode) = guards.get("pauseMode").and_then(Value::as_str).and_then(parse_pause_mode) {
            settings.pause_mode = mode;
        }
        if let Some(secs) = guards.get("pauseTimeoutSecs").and_then(Value::as_u64) {
            settings.pause_timeout_secs = secs.clamp(1, 3600) as u32;
        }
        let ids = |key: &str| -> HashSet<String> {
            guards
                .get(key)
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default()
        };
        settings.off = ids("off");
        settings.on = ids("on");
        if let Some(packs) = guards.get("packs").and_then(Value::as_object) {
            settings.packs = packs.iter().filter_map(|(pack, on)| Some((pack.clone(), on.as_bool()?))).collect();
        }
        if let Some(thresholds) = guards.get("thresholds").and_then(Value::as_object) {
            settings.thresholds = thresholds
                .iter()
                .filter_map(|(id, n)| Some((id.clone(), n.as_u64().filter(|n| *n >= 1)?.min(u64::from(u32::MAX)) as u32)))
                .collect();
        }
        settings.judge_model = guards.get("judgeModel").and_then(Value::as_str).map(str::to_owned);
        if let Some(on) = guards.get("learn").and_then(Value::as_bool) {
            settings.learn = on;
        }
        settings.learn_model = guards.get("learnModel").and_then(Value::as_str).map(str::to_owned);
        settings.team_ask_first = guards.get("teamAskFirst").and_then(Value::as_bool).unwrap_or(false);
        settings
    }

    pub(crate) fn load(agent_dir: &Path) -> Self {
        let (values, _) = dove_config::agent::load_resolved_agent_values(agent_dir);
        let guards_obj = values.get(dove_config::agent::keys::GUARDS).cloned();
        let wrapper = guards_obj.map(|g| serde_json::json!({ "guards": g }));
        Self::from_config(wrapper.as_ref())
    }

    fn pack_on(&self, pack: &str) -> bool {
        self.packs.get(pack).copied().unwrap_or(true)
    }

    /// `guard` with the settings applied: on or off, its threshold, the
    /// team guard's ladder.
    fn apply(&self, mut guard: Guard) -> Guard {
        let pack_on = guard.source.pack.as_deref().is_none_or(|pack| self.pack_on(pack));
        guard.enabled = if self.off.contains(&*guard.id) {
            false
        } else if self.on.contains(&*guard.id) {
            true
        } else {
            guard.default_enabled && pack_on
        };
        if let Some(threshold) = self.thresholds.get(&*guard.id) {
            guard.threshold = *threshold;
        }
        if self.team_ask_first && guard.source.origin == GuardOrigin::Builtin && guard.detector == Some(Detector::TeamOverlap) {
            guard.ladder = vec![GuardResponse::Pause];
        }
        guard
    }
}

/// Every guard the user has for a project, the packs, and what couldn't be
/// read.
#[derive(Clone, Debug)]
pub struct Catalog {
    /// Guards at all (`guards.enabled`).
    pub enabled: bool,
    /// What happens when a guard reaches its `Pause` rung (`guards.pauseMode`).
    pub pause_mode: GuardPauseMode,
    /// Seconds before a paused guard continues on its own (`guards.pauseTimeoutSecs`).
    pub pause_timeout_secs: u32,
    /// Guards drafted from the user's corrections (`guards.learn`).
    pub learn: bool,
    /// Built-in first, then the project's and the personal ones; a
    /// file guard shadows a farther one of the same id (reported).
    pub guards: Vec<Guard>,
    pub packs: Vec<Pack>,
    pub problems: Vec<GuardProblem>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            enabled: false,
            pause_mode: GuardPauseMode::AutoContinue,
            pause_timeout_secs: DEFAULT_PAUSE_TIMEOUT_SECS,
            learn: false,
            guards: Vec::new(),
            packs: Vec::new(),
            problems: Vec::new(),
        }
    }
}

/// A built-in pack.
#[derive(Clone, Debug, PartialEq)]
pub struct Pack {
    pub id: Arc<str>,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub guards: Vec<GuardId>,
}

/// `.dove/guards` of `cwd` and the folders above it, nearest first (the
/// first is where a new project guard goes).
pub fn project_dirs(cwd: &Path) -> Vec<PathBuf> {
    ancestors(cwd).map(|dir| dir.join(".dove").join("guards")).collect()
}

/// Where personal guards live: `agent_dir/guards`.
pub fn personal_dir(agent_dir: &Path) -> PathBuf {
    agent_dir.join("guards")
}

/// `cwd` and its parents, up to (not past) the user's home.
fn ancestors(cwd: &Path) -> impl Iterator<Item = &Path> {
    let home = crate::runtime::home_dir();
    let mut done = false;
    cwd.ancestors().take_while(move |dir| {
        if done {
            return false;
        }
        if home.as_deref() == Some(*dir) {
            done = true;
        }
        true
    })
}

/// Every guard for `cwd` with the settings in `agent_dir` applied.
pub fn catalog(cwd: &Path, agent_dir: &Path) -> Catalog {
    let settings = GuardSettings::load(agent_dir);
    let (guards, problems) = discover(cwd, agent_dir);
    let guards: Vec<Guard> = guards.into_iter().map(|guard| settings.apply(guard)).collect();
    let packs = PACKS
        .iter()
        .map(|pack| Pack {
            id: pack.id.into(),
            name: pack.name.into(),
            description: pack.description.into(),
            enabled: settings.pack_on(pack.id),
            guards: guards.iter().filter(|guard| guard.source.pack.as_deref() == Some(pack.id)).map(|guard| guard.id.clone()).collect(),
        })
        .collect();
    Catalog {
        enabled: settings.enabled,
        pause_mode: settings.pause_mode,
        pause_timeout_secs: settings.pause_timeout_secs,
        learn: settings.learn,
        guards,
        packs,
        problems,
    }
}

/// The guards of every source, unsettled, and the problems.
fn discover(cwd: &Path, agent_dir: &Path) -> (Vec<Guard>, Vec<GuardProblem>) {
    let mut guards = builtin_guards();
    let mut problems = Vec::new();
    let mut seen: HashMap<GuardId, Option<PathBuf>> = guards.iter().map(|guard| (guard.id.clone(), None)).collect();
    let mut dirs: Vec<(PathBuf, GuardOrigin)> = project_dirs(cwd).into_iter().map(|dir| (dir, GuardOrigin::Project)).collect();
    dirs.push((personal_dir(agent_dir), GuardOrigin::Personal));
    for (dir, origin) in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) && path.is_file())
            .collect();
        files.sort();
        for path in files {
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_owned) else { continue };
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) => {
                    problems.push(problem(Some(path.clone()), Some(&id), format!("can't read it: {error}")));
                    continue;
                }
            };
            let source = GuardSource { origin, pack: None, path: Some(path.clone()) };
            match parse_guard(&id, &text, source) {
                Ok(guard) => {
                    if let Some(first) = seen.get(&guard.id) {
                        let by = first.as_ref().map_or_else(|| "a built-in guard".to_owned(), |path| path.display().to_string());
                        problems.push(problem(Some(path.clone()), Some(&id), format!("skipped: {by} has the same id")));
                        continue;
                    }
                    if let Err(error) = super::matcher::validate(&guard) {
                        problems.push(problem(Some(path.clone()), Some(&id), error));
                        continue;
                    }
                    seen.insert(guard.id.clone(), Some(path));
                    guards.push(guard);
                }
                Err(error) => problems.push(problem(Some(path), Some(&id), error)),
            }
        }
    }
    (guards, problems)
}

/// What a session runs: the enabled guards (all of them when the session's
/// flow turns some on by id, see [`flow_guards`]), the settings and the
/// problems to report.
pub(crate) fn compile_session(cwd: &Path, agent_dir: &Path) -> (Catalog, GuardSettings) {
    let settings = GuardSettings::load(agent_dir);
    (catalog(cwd, agent_dir), settings)
}

/// What the guards of `cwd` are read from, as one number: every guard file
/// (name, size, time) and `config.json`'s. A session reads its guards again
/// when it changes (a guard saved from Settings or from a suggestion
/// applies from the next prompt).
pub(crate) fn stamp(cwd: &Path, agent_dir: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut dirs = project_dirs(cwd);
    dirs.push(personal_dir(agent_dir));
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut files: Vec<(std::ffi::OsString, u64, Option<std::time::SystemTime>)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                Some((entry.file_name(), metadata.len(), metadata.modified().ok()))
            })
            .collect();
        files.sort();
        dir.hash(&mut hasher);
        files.hash(&mut hasher);
    }
    if let Some(stamp) = dove_config::agent::agent_config_stamp(agent_dir) {
        stamp.hash(&mut hasher);
    }
    hasher.finish()
}

/// The guards `refs` (a flow's, or a node's) turn on: those of `catalog`
/// by id (on even if the user has them off), and the inline ones. Unknown
/// ids and bad inline guards are problems.
pub fn flow_guards(refs: &[GuardRef], catalog: &Catalog) -> (Vec<Guard>, Vec<GuardProblem>) {
    let (mut guards, mut problems) = (Vec::new(), Vec::new());
    for guard_ref in refs {
        match guard_ref {
            GuardRef::Id(id) => match catalog.guards.iter().find(|guard| &*guard.id == id) {
                Some(guard) => guards.push(Guard { enabled: true, ..guard.clone() }),
                None => problems.push(problem(None, Some(id), "the flow names a guard that doesn't exist")),
            },
            GuardRef::Inline { name, text } => {
                let source = GuardSource { origin: GuardOrigin::Flow, pack: None, path: None };
                match parse_guard(name, text, source).and_then(|guard| super::matcher::validate(&guard).map(|()| guard)) {
                    Ok(guard) => guards.push(guard),
                    Err(error) => problems.push(problem(None, Some(name), error)),
                }
            }
        }
    }
    (guards, problems)
}

/// Turn guard `id` on or off for every project (`guards.on`/`guards.off`).
pub fn set_enabled(agent_dir: &Path, id: &str, on: bool) -> anyhow::Result<()> {
    update_guards(agent_dir, |guards| {
        for (list, add) in [("on", on), ("off", !on)] {
            let entry = guards.entry(list).or_insert_with(|| Value::Array(Vec::new()));
            if !entry.is_array() {
                *entry = Value::Array(Vec::new());
            }
            let items = entry.as_array_mut().expect("an array");
            items.retain(|item| item.as_str() != Some(id));
            if add {
                items.push(Value::String(id.to_owned()));
            }
        }
    })
}

/// Turn built-in pack `pack` on or off (`guards.packs`).
pub fn set_pack_enabled(agent_dir: &Path, pack: &str, on: bool) -> anyhow::Result<()> {
    if !PACKS.iter().any(|known| known.id == pack) {
        bail!("there is no guard pack `{pack}`");
    }
    update_guards(agent_dir, |guards| {
        let packs = guards.entry("packs").or_insert_with(|| Value::Object(Map::new()));
        if !packs.is_object() {
            *packs = Value::Object(Map::new());
        }
        packs.as_object_mut().expect("an object").insert(pack.to_owned(), on.into());
    })
}

/// Guards at all (`guards.enabled`).
pub fn set_guards_enabled(agent_dir: &Path, on: bool) -> anyhow::Result<()> {
    update_guards(agent_dir, |guards| {
        guards.insert("enabled".to_owned(), on.into());
    })
}

/// What happens when a guard reaches its `Pause` rung (`guards.pauseMode`).
pub fn set_pause_mode(agent_dir: &Path, mode: GuardPauseMode) -> anyhow::Result<()> {
    update_guards(agent_dir, |guards| {
        guards.insert("pauseMode".to_owned(), pause_mode_name(mode).into());
    })
}

/// Seconds before a paused guard continues on its own (`guards.pauseTimeoutSecs`).
pub fn set_pause_timeout_secs(agent_dir: &Path, secs: u32) -> anyhow::Result<()> {
    let secs = secs.clamp(1, 3600);
    update_guards(agent_dir, |guards| {
        guards.insert("pauseTimeoutSecs".to_owned(), secs.into());
    })
}

fn parse_pause_mode(raw: &str) -> Option<GuardPauseMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto_continue" | "auto-continue" | "continue" => Some(GuardPauseMode::AutoContinue),
        "wait" => Some(GuardPauseMode::Wait),
        "nudge" | "never_pause" | "never-pause" => Some(GuardPauseMode::Nudge),
        _ => None,
    }
}

fn pause_mode_name(mode: GuardPauseMode) -> &'static str {
    match mode {
        GuardPauseMode::AutoContinue => "auto_continue",
        GuardPauseMode::Wait => "wait",
        GuardPauseMode::Nudge => "nudge",
    }
}

/// Guards drafted from the user's corrections (`guards.learn`).
pub fn set_learning(agent_dir: &Path, on: bool) -> anyhow::Result<()> {
    update_guards(agent_dir, |guards| {
        guards.insert("learn".to_owned(), on.into());
    })
}

/// Live Share: pause for the user on an edit that would conflict with a
/// teammate's change, instead of sending the agent to coordinate
/// (`guards.teamAskFirst`).
pub fn set_team_ask_first(agent_dir: &Path, on: bool) -> anyhow::Result<()> {
    update_guards(agent_dir, |guards| {
        guards.insert("teamAskFirst".to_owned(), on.into());
    })
}

/// Whether an edit that would conflict with a teammate's change pauses for
/// the user (`guards.teamAskFirst`).
pub fn team_ask_first(agent_dir: &Path) -> bool {
    GuardSettings::load(agent_dir).team_ask_first
}

fn update_guards(agent_dir: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> anyhow::Result<()> {
    dove_config::agent::update_agent_object_setting(agent_dir, dove_config::agent::keys::GUARDS, change)
}

/// Write guard `id` to `dir/<id>.md` (a project or personal guards folder)
/// once `text` parses and its conditions compile; returns the path.
pub fn save_guard(dir: &Path, id: &str, text: &str) -> anyhow::Result<PathBuf> {
    let valid = !id.is_empty() && id.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')) && !id.starts_with('.');
    if !valid {
        bail!("a guard id is letters, digits, `-`, `_` and `.`: `{id}` isn't");
    }
    let source = GuardSource { origin: GuardOrigin::Project, pack: None, path: None };
    let guard = parse_guard(id, text, source).map_err(anyhow::Error::msg)?;
    super::matcher::validate(&guard).map_err(anyhow::Error::msg)?;
    fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
    let path = dir.join(format!("{id}.md"));
    fs::write(&path, text).with_context(|| format!("can't write {}", path.display()))?;
    Ok(path)
}

/// Delete a guard file.
pub fn delete_guard(path: &Path) -> anyhow::Result<()> {
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
        bail!("{} isn't a guard file", path.display());
    }
    fs::remove_file(path).with_context(|| format!("can't delete {}", path.display()))
}
