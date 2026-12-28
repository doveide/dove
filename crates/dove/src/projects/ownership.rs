//! Match a task folder or worktree to its open project.

use std::path::{Path, PathBuf};

use gpui_kit::{App, SharedString};

/// Every window's open projects: name, folder, and the folder of its task
/// worktrees.
pub(crate) fn open_projects(cx: &App) -> Vec<(SharedString, PathBuf, PathBuf)> {
    crate::projects::open_roots(cx)
        .into_iter()
        .map(|root| (crate::pages::settings::rows::project_name(&root), crate::shell::branches::task_trees(&root), root))
        .collect()
}

/// The name of the project work in `cwd` is on: in its folder or one of its
/// task worktrees, the innermost project when they nest.
pub(crate) fn project_of(cwd: &Path, projects: &[(SharedString, PathBuf, PathBuf)]) -> Option<SharedString> {
    owner_of(cwd, projects).map(|(name, ..)| name.clone())
}

pub(crate) fn root_of(cwd: &Path, cx: &App) -> Option<PathBuf> {
    let projects = open_projects(cx);
    owner_of(cwd, &projects).map(|(_, _, root)| root.clone())
}

fn owner_of<'a>(cwd: &Path, projects: &'a [(SharedString, PathBuf, PathBuf)]) -> Option<&'a (SharedString, PathBuf, PathBuf)> {
    projects
        .iter()
        .filter(|(_, trees, root)| crate::tasks::belongs(Some(root), Some(trees), cwd))
        .max_by_key(|(_, _, root)| root.as_os_str().len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_is_labelled_with_the_project_it_works_on() {
        let p = |path: &str| PathBuf::from(path);
        let projects = vec![
            (SharedString::from("tiny-git"), p("/data/task-trees/tiny-git-165da611"), p("/projects/tiny-git")),
            (SharedString::from("lisp"), p("/data/task-trees/lisp-0000beef"), p("/projects/lisp")),
            (SharedString::from("nested"), p("/data/nested"), p("/projects/lisp/nested")),
        ];
        assert_eq!(project_of(&p("/projects/lisp/src"), &projects).as_deref(), Some("lisp"));
        assert_eq!(
            project_of(&p("/data/task-trees/tiny-git-165da611/task-implement-tiny"), &projects).as_deref(),
            Some("tiny-git"),
            "a task worktree is its project's"
        );
        assert_eq!(project_of(&p("/projects/lisp/nested/src"), &projects).as_deref(), Some("nested"));
        assert_eq!(project_of(&p("/elsewhere"), &projects), None);
    }
}
