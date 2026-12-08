//! Flows that live in a project, so git shares them, diffs them and keeps
//! their history:
//!
//! ```text
//! <root>/.dove/flows/<slug>.json   one flow (FlowFile JSON, readable)
//! ```
//!
//! Anyone who clones the project gets them. A project flow is named by a
//! reference, `project:<slug>` ([`reference`]): the index maps a project to
//! one like to a saved flow's id, and the runtime finds the file again from
//! the session's folder ([`mapped_file`]), so each worktree runs its own
//! checkout of it. Every save also keeps a copy on this computer
//! ([`crate::saves`]) for the flow's Versions.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    LoadError,
    model::{Flow, FlowId},
    saves,
};

/// The folder, relative to the project root.
pub const DIR: &str = ".dove/flows";
/// A project flow file's extension.
pub const EXTENSION: &str = "json";
/// A [`reference`]'s prefix.
pub const PREFIX: &str = "project:";

/// `<root>/.dove/flows`.
pub fn dir(root: &Path) -> PathBuf {
    root.join(".dove").join("flows")
}

/// Whether `path` is a project flow file: a `.json` straight inside a
/// `.dove/flows` folder.
pub fn is_flow_file(path: &Path) -> bool {
    let Some(parent) = path.parent() else { return false };
    path.extension().is_some_and(|ext| ext == EXTENSION)
        && parent.file_name().is_some_and(|name| name == "flows")
        && parent.parent().and_then(Path::file_name).is_some_and(|name| name == ".dove")
}

/// How the index and a session name the flow in `path`: `project:<slug>`.
pub fn reference(path: &Path) -> FlowId {
    FlowId::new(format!("{PREFIX}{}", path.file_stem().map(|stem| stem.to_string_lossy()).unwrap_or_default()))
}

/// The slug a [`reference`] names, if it names a project flow.
pub fn referenced(id: &FlowId) -> Option<&str> {
    id.as_str().strip_prefix(PREFIX).filter(|slug| valid_slug(slug))
}

/// The file a project reference names for a session in `cwd`: the first
/// `.dove/flows/<slug>.json` up from `cwd` (the checkout the session runs
/// in, so a worktree runs its own copy).
pub fn mapped_file(cwd: &Path, id: &FlowId) -> Option<PathBuf> {
    let slug = referenced(id)?;
    cwd.ancestors().map(|dir| self::dir(dir).join(format!("{slug}.{EXTENSION}"))).find(|path| path.is_file())
}

/// The project's flows, by file name, whether or not each opens.
pub fn list(root: &Path) -> Vec<(PathBuf, Result<Flow, LoadError>)> {
    let Ok(entries) = fs::read_dir(dir(root)) else { return Vec::new() };
    let mut flows: Vec<(PathBuf, Result<Flow, LoadError>)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_flow_file(path))
        .map(|path| {
            let flow = read(&path);
            (path, flow)
        })
        .collect();
    flows.sort_by(|a, b| a.0.file_stem().cmp(&b.0.file_stem()));
    flows
}

/// The flow in `path`. Its id is the one the file holds (runs are kept by
/// it); the index names it by its [`reference`].
pub fn read(path: &Path) -> Result<Flow, LoadError> {
    let text = fs::read_to_string(path).map_err(|error| LoadError::Io(error.to_string()))?;
    crate::parse(&text)
}

/// The text `path` holds for `flow`. A flow without an id of its own (a
/// template, a reference) keeps the id the file already has, else gets a
/// new one, so runs of two projects' flows of one name never mix.
pub fn to_text(path: &Path, flow: &Flow) -> String {
    let mut flow = flow.clone();
    if !own_id(&flow.id) {
        flow.id = read(path).ok().map(|file| file.id).filter(own_id).unwrap_or_else(crate::store::new_id);
    }
    crate::to_json(&flow)
}

/// Whether `id` is a flow's own (a uuid), not a reference or empty.
fn own_id(id: &FlowId) -> bool {
    uuid::Uuid::parse_str(id.as_str()).is_ok()
}

/// Writes `flow` to `path` (atomically) and keeps the save on this computer
/// for its Versions.
pub fn save(path: &Path, flow: &Flow) -> io::Result<()> {
    save_noted(path, flow, None)
}

/// [`save`] with a note the Versions list shows under it ("Built with AI,
/// kept by you").
pub fn save_noted(path: &Path, flow: &Flow, note: Option<&str>) -> io::Result<()> {
    crate::store::write_atomic(path, to_text(path, flow).as_bytes())?;
    let _ = saves::record(&saves::project_dir(path), flow, note, saves::now_ms());
    Ok(())
}

/// A new project flow from `flow` (a template, a copy, one added from a
/// link) under a new id, at a free path named after it; returns the path.
pub fn create(root: &Path, flow: &Flow) -> io::Result<PathBuf> {
    let path = free_path(root, &flow.name);
    save(&path, &Flow { id: crate::store::new_id(), rev: 0, ..flow.clone() })?;
    Ok(path)
}

/// Puts `flow` in the project keeping its id (a flow of yours moved in, a
/// new flow tried before its first save), so its runs stay its own;
/// returns the path.
pub fn adopt(root: &Path, flow: &Flow) -> io::Result<PathBuf> {
    let path = free_path(root, &flow.name);
    save(&path, flow)?;
    Ok(path)
}

/// Removes the file. Its saves stay, so Versions still knows it.
pub fn delete(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

/// The project's flow file that has flow `id`, whatever its file is named
/// now.
pub fn find(root: &Path, id: &FlowId) -> Option<PathBuf> {
    if !own_id(id) {
        return None;
    }
    list(root).into_iter().find_map(|(path, flow)| flow.is_ok_and(|flow| flow.id == *id).then_some(path))
}

/// Whether flow `id` was a flow of the project at `root`: its file is gone
/// but the saves its Versions kept say it was here.
pub fn was_here(root: &Path, id: &FlowId) -> bool {
    let Ok(files) = fs::read_dir(saves::project_saves(&dir(root))) else { return false };
    own_id(id) && files.filter_map(Result::ok).any(|file| saves::newest(&file.path()).is_some_and(|save| save.flow.id == *id))
}

/// `Reverse a function` → `reverse-a-function`; `flow` when nothing is left.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.truncate(60);
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "flow".into() } else { out }
}

fn valid_slug(slug: &str) -> bool {
    !slug.is_empty() && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') && !slug.starts_with('.')
}

/// `<dir>/<slug>.json`, or `<slug>-2.json`, `<slug>-3.json`… when taken.
pub fn free_path(root: &Path, name: &str) -> PathBuf {
    let dir = dir(root);
    let base = slug(name);
    let candidate = |n: usize| if n == 1 { dir.join(format!("{base}.{EXTENSION}")) } else { dir.join(format!("{base}-{n}.{EXTENSION}")) };
    (1..).map(candidate).find(|path| !path.exists()).expect("a free name")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-flow-project-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn flow(name: &str) -> Flow {
        let mut flow = crate::templates::template("blank").unwrap();
        flow.name = name.into();
        flow
    }

    #[test]
    fn slugs_read_as_file_names() {
        assert_eq!(slug("Reverse a function"), "reverse-a-function");
        assert_eq!(slug("  Opus plans, DeepSeek codes!  "), "opus-plans-deepseek-codes");
        assert_eq!(slug("Ünïcode ✓"), "n-code");
        assert_eq!(slug("✓✓"), "flow");
    }

    /// A new flow takes a free file name; it reads back under its project
    /// reference, and a session anywhere below the root finds it again.
    #[test]
    fn create_list_and_find_again() {
        let root = temp("create");
        let first = create(&root, &flow("Fix PR comments")).unwrap();
        let second = create(&root, &flow("Fix PR comments")).unwrap();
        assert_eq!(first, dir(&root).join("fix-pr-comments.json"));
        assert_eq!(second, dir(&root).join("fix-pr-comments-2.json"));
        assert!(is_flow_file(&first));
        assert!(!is_flow_file(&root.join("fix-pr-comments.json")));
        let listed: Vec<_> = list(&root).into_iter().map(|(path, flow)| (reference(&path), flow.unwrap().id)).collect();
        assert_eq!(listed[0].0, FlowId::new("project:fix-pr-comments"));
        assert_eq!(listed[1].0, FlowId::new("project:fix-pr-comments-2"));
        // Each file has an id of its own, kept by later saves.
        assert!(own_id(&listed[0].1) && own_id(&listed[1].1) && listed[0].1 != listed[1].1);
        save(&first, &flow("Renamed")).unwrap();
        assert_eq!(read(&first).unwrap().id, listed[0].1);
        let deep = root.join("crates").join("x");
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(mapped_file(&deep, &reference(&first)), Some(first.clone()));
        assert_eq!(mapped_file(&deep, &FlowId::new("project:gone")), None);
        assert_eq!(mapped_file(&deep, &FlowId::new("project:../x")), None);
        let _ = fs::remove_dir_all(&root);
    }
}
