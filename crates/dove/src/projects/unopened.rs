//! What waits on you in projects not opened since dove started: the tasks
//! dove's closing cut off ([`crate::pages::agents::cut_off_chats`]) and the
//! tasks it kept waiting for you to start them ([`crate::ai::queue`]). Each
//! comes back as a task once its project opens; until then the status
//! bar's "7 need you in other projects" and the projects list count them,
//! read once as dove starts, without opening the projects.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::*;

use super::Shells;

#[derive(Default)]
struct Unopened {
    /// The chats dove's closing cut off, each with the project it belongs
    /// to among those dove knew (open or recent) as it started.
    chats: Vec<(Arc<str>, PathBuf)>,
    /// Projects opened since: their tasks are back, or on their way back,
    /// and count as tasks.
    opened: Vec<PathBuf>,
    /// The read started.
    started: bool,
}

impl Global for Unopened {}

/// Read, once, what waits on you in every project dove knows (the open
/// ones, `open` this window's, and the recent ones), then redraw what
/// counts it.
pub fn init(open: &[PathBuf], cx: &mut App) {
    if std::mem::replace(&mut cx.default_global::<Unopened>().started, true) {
        return;
    }
    crate::ai::queue::load(cx);
    let mut roots = super::open_roots(cx);
    roots.extend(open.iter().cloned());
    roots
        .extend(crate::settings::state::read(|stored| stored.projects.recent.iter().map(|recent| recent.path.clone()).collect::<Vec<_>>()));
    let read = cx.background_spawn(async move {
        let found = crate::pages::agents::cut_off_chats(&*dove_agents::native::sessions()?)?;
        anyhow::Ok(by_project(&roots, found))
    });
    cx.spawn(async move |cx| {
        let chats = match read.await {
            Ok(chats) => chats,
            Err(error) => {
                log::warn!("reading the interrupted tasks of the projects failed: {error:#}");
                return;
            }
        };
        if chats.is_empty() {
            return;
        }
        cx.update(|cx| {
            cx.default_global::<Unopened>().chats = chats;
            refresh(cx);
        });
    })
    .detach();
}

/// `found` (cut-off chats, each with the folder it ran in) by the project
/// each belongs to among `roots`, every one resolved as dove opens it: the
/// settings keep a recent project as it was opened (through a link, say),
/// and a project is shown and counted by its real folder. A chat's folder
/// is taken as it kept it (a task worktree, under dove's own folder), else
/// resolved too. A chat of no project dove lists is left out.
fn by_project(roots: &[PathBuf], found: Vec<(Arc<str>, PathBuf)>) -> Vec<(Arc<str>, PathBuf)> {
    let roots: Vec<PathBuf> = roots.iter().map(|root| super::project_root(root)).collect();
    found
        .into_iter()
        .filter_map(|(id, cwd)| Some((id, project_of(&roots, &cwd).or_else(|| project_of(&roots, &super::project_root(&cwd)))?)))
        .collect()
}

/// The project at `root` opened: its tasks are tasks again.
pub fn opened(root: &Path, cx: &mut App) {
    let unopened = cx.default_global::<Unopened>();
    if !unopened.opened.iter().any(|known| dove_os::paths::same_path(known, root)) {
        unopened.opened.push(root.to_path_buf());
    }
}

/// What waits on you in the project at `root` while it isn't open.
pub fn count(root: &Path, cx: &App) -> usize {
    tally(cx, Some(root)).0
}

/// What waits on you in the projects not open but `root`'s.
pub fn count_outside(root: &Path, cx: &App) -> usize {
    tally(cx, Some(root)).1
}

/// [`split`] over what was read and the kept tasks not back yet.
fn tally(cx: &App, root: Option<&Path>) -> (usize, usize) {
    let Some(unopened) = cx.try_global::<Unopened>() else { return (0, 0) };
    let parked = crate::ai::queue::parked_projects(cx);
    let waiting = unopened.chats.iter().map(|(_, project)| project.as_path()).chain(parked);
    split(waiting, &unopened.opened, root)
}

/// Of `waiting` (each the project a task waits on you in), how many are
/// `root`'s and how many another project's, leaving out the projects
/// `opened` (their tasks count as tasks).
fn split<'a>(waiting: impl IntoIterator<Item = &'a Path>, opened: &[PathBuf], root: Option<&Path>) -> (usize, usize) {
    let mut counts = (0, 0);
    for project in waiting {
        if opened.iter().any(|known| dove_os::paths::same_path(known, project)) {
            continue;
        }
        if root.is_some_and(|root| dove_os::paths::same_path(root, project)) {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }
    }
    counts
}

/// Which of `roots` a chat that ran in `cwd` belongs to: the deepest one
/// holding it, or whose task worktrees do.
fn project_of(roots: &[PathBuf], cwd: &Path) -> Option<PathBuf> {
    let held = |root: &PathBuf| dove_os::paths::within(root, cwd) || dove_os::paths::within(&crate::shell::branches::task_trees(root), cwd);
    roots.iter().filter(|root| held(root)).max_by_key(|root| root.as_os_str().len()).cloned()
}

/// Read the projects' statuses again in every window.
fn refresh(cx: &mut App) {
    let shells: Vec<_> =
        cx.try_global::<Shells>().map(|shells| shells.0.iter().filter_map(|(_, shell)| shell.upgrade()).collect()).unwrap_or_default();
    for shell in shells {
        shell.update(cx, |shell, cx| shell.refresh(cx));
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{project_of, split};

    #[test]
    fn what_waits_in_a_project_not_opened_counts_there_and_elsewhere() {
        let (app, cli, web) = (Path::new("/work/app"), Path::new("/work/cli"), Path::new("/work/web"));
        let waiting = [app, cli, cli, web];
        assert_eq!(split(waiting, &[], Some(app)), (1, 3), "the front project's own, then the other projects'");
        assert_eq!(split(waiting, &[web.to_path_buf()], Some(app)), (1, 2), "an opened project's tasks are tasks");
        assert_eq!(split(waiting, &[app.to_path_buf(), cli.to_path_buf(), web.to_path_buf()], Some(app)), (0, 0));
    }

    #[test]
    fn a_chat_belongs_to_the_deepest_project_holding_it() {
        let roots = [PathBuf::from("/work"), PathBuf::from("/work/app")];
        assert_eq!(project_of(&roots, Path::new("/work/app/src")), Some(PathBuf::from("/work/app")));
        assert_eq!(project_of(&roots, Path::new("/work/notes")), Some(PathBuf::from("/work")));
        assert_eq!(project_of(&roots, Path::new("/elsewhere")), None, "a project dove doesn't list isn't counted");
    }

    /// After Quit › Pause the settings keep the recent projects as they were
    /// opened (here through a link to the real folders), the session store
    /// the real folder each chat ran in: the tasks dove's closing cut off in
    /// projects not opened yet still count, as their projects' own.
    #[cfg(unix)]
    #[test]
    fn a_recent_project_kept_through_a_link_counts_its_cut_off_tasks() {
        use super::by_project;
        use dove_agent::{
            EntryBody, SessionStore,
            session::context::{TURN_END, TURN_START},
        };
        use dove_llm::{Content, Message, UserMessage};
        let dir = std::env::temp_dir().join(format!("dove-unopened-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("Projects").join("test-doves");
        for project in ["kv-store", "notes-web", "hex-dump"] {
            std::fs::create_dir_all(real.join(project)).unwrap();
        }
        let link = dir.join("home").join("test-doves");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let folder = |project: &str| std::fs::canonicalize(real.join(project)).unwrap();

        let store = SessionStore::open(&dir.join("agent")).unwrap();
        let turn = |kind: &str| EntryBody::Custom { custom_type: kind.into(), data: serde_json::Value::Null };
        let asked = |text: &str| EntryBody::Message {
            message: Message::User(UserMessage { content: vec![Content::Text { text: text.into(), text_signature: None }], timestamp: 0 }),
        };
        let chat = |project: &str, entries: Vec<EntryBody>| {
            let id = store.create(&folder(project)).unwrap().id;
            for entry in entries {
                store.append(&id, entry).unwrap();
            }
        };
        chat("kv-store", vec![turn(TURN_START), asked("build the store"), turn(TURN_END)]);
        chat("notes-web", vec![turn(TURN_START), asked("build the notes app")]);
        chat("hex-dump", vec![turn(TURN_START), asked("build hexd")]);

        let found = crate::pages::agents::cut_off_chats(&store).unwrap();
        let roots: Vec<PathBuf> = ["kv-store", "notes-web", "hex-dump"].iter().map(|project| link.join(project)).collect();
        let mut projects: Vec<PathBuf> = by_project(&roots, found).into_iter().map(|(_, project)| project).collect();
        projects.sort();
        assert_eq!(projects, [folder("hex-dump"), folder("notes-web")]);
        // Relaunched on kv-store: both wait elsewhere.
        let kv = folder("kv-store");
        assert_eq!(split(projects.iter().map(PathBuf::as_path), std::slice::from_ref(&kv), Some(&kv)), (0, 2));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
