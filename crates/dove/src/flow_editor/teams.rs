//! Teams you can reuse (141904's "Save as a team you can reuse"): each one
//! a JSON file of its [`Swarm`] under the agent directory's `teams/`,
//! listed under Team in Add a node and placed from there as a copy.

use std::{
    io,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

use dove_flow::model::Swarm;

/// The teams as last read; saving or removing one reads them again.
static CACHE: Mutex<Option<Vec<Swarm>>> = Mutex::new(None);

fn forget() {
    *CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

fn dir() -> Option<PathBuf> {
    dove_agents::native::agent_dir().map(|dir| dir.join("teams"))
}

fn file(name: &str) -> Option<PathBuf> {
    let slug = dove_flow::project::slug(name);
    dir().map(|dir| dir.join(format!("{}.json", if slug.is_empty() { "team" } else { &slug })))
}

/// Whether a team named `name` is saved for reuse.
pub fn is_saved(name: &str) -> bool {
    list().iter().any(|team| team.name == name)
}

/// Save `team` for reuse (by its name; the same name is replaced).
pub fn save(team: &Swarm) -> io::Result<()> {
    let path = file(&team.name).ok_or_else(|| io::Error::other("no configuration folder"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(team).map_err(io::Error::other)?;
    let written = dove_flow::store::write_atomic(&path, text.as_bytes());
    forget();
    written
}

/// Stop offering the team named `name`.
pub fn remove(name: &str) -> io::Result<()> {
    let removed = match file(name) {
        Some(path) if path.is_file() => std::fs::remove_file(path),
        _ => Ok(()),
    };
    forget();
    removed
}

/// Every saved team, by name.
pub fn list() -> Vec<Swarm> {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(read).clone()
}

fn read() -> Vec<Swarm> {
    let Some(dir) = dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut teams: Vec<Swarm> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<Swarm>(&text).ok())
        .collect();
    teams.sort_by(|a, b| a.name.cmp(&b.name));
    teams
}
