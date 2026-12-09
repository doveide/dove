//! Teams you can reuse (141904's "Save as a team you can reuse"): each one
//! a JSON file of its [`Swarm`] under the agent directory's `teams/`,
//! listed under Team in Add a node and placed from there as a copy.

use std::{
    io,
    path::{Path, PathBuf},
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

/// The file in `dir` holding the team named exactly `name`.
fn holding(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .find(|path| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str::<Swarm>(&text).ok())
                .is_some_and(|team| team.name == name)
        })
}

/// Where the team named `name` goes in `dir`: the file holding it, else a
/// free one named after it (`review-team.json`, `review-team-2.json`…), so
/// two names that read alike ("Review team", "review-team") keep a file each.
fn file_in(dir: &Path, name: &str) -> PathBuf {
    if let Some(held) = holding(dir, name) {
        return held;
    }
    let slug = dove_flow::project::slug(name);
    let candidate = |n: usize| if n == 1 { dir.join(format!("{slug}.json")) } else { dir.join(format!("{slug}-{n}.json")) };
    (1..).map(candidate).find(|path| !path.exists()).expect("a free name")
}

/// Whether a team named `name` is saved for reuse.
pub fn is_saved(name: &str) -> bool {
    list().iter().any(|team| team.name == name)
}

/// Save `team` for reuse (by its name; the same name is replaced).
pub fn save(team: &Swarm) -> io::Result<()> {
    let dir = dir().ok_or_else(|| io::Error::other("no configuration folder"))?;
    let written = save_in(&dir, team);
    forget();
    written
}

fn save_in(dir: &Path, team: &Swarm) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string_pretty(team).map_err(io::Error::other)?;
    dove_flow::store::write_atomic(&file_in(dir, &team.name), text.as_bytes())
}

/// Stop offering the team named `name`.
pub fn remove(name: &str) -> io::Result<()> {
    let removed = match dir() {
        Some(dir) => remove_in(&dir, name),
        None => Ok(()),
    };
    forget();
    removed
}

fn remove_in(dir: &Path, name: &str) -> io::Result<()> {
    match holding(dir, name) {
        Some(path) => std::fs::remove_file(path),
        None => Ok(()),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn team(name: &str) -> Swarm {
        Swarm { name: name.to_owned(), ..Swarm::default() }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn teams_whose_names_read_alike_keep_a_file_each() {
        let dir = std::env::temp_dir().join(format!("dove-teams-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        save_in(&dir, &team("Review team")).unwrap();
        save_in(&dir, &team("review-team")).unwrap();
        // No ASCII letter or digit in either name.
        save_in(&dir, &team("チーム")).unwrap();
        save_in(&dir, &team("Команда")).unwrap();
        assert_eq!(names(&dir), ["flow-2.json", "flow.json", "review-team-2.json", "review-team.json"]);
        // The same name again replaces its own file.
        let mut again = team("review-team");
        again.questions = Some(3);
        save_in(&dir, &again).unwrap();
        assert_eq!(names(&dir).len(), 4);
        assert_eq!(holding(&dir, "review-team").unwrap(), dir.join("review-team-2.json"));
        // Turning one off removes its file only.
        remove_in(&dir, "Review team").unwrap();
        assert!(holding(&dir, "review-team").is_some());
        assert_eq!(holding(&dir, "Review team"), None);
        remove_in(&dir, "チーム").unwrap();
        assert!(holding(&dir, "Команда").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
