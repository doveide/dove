//! The tree's right-click menus ("File tree · interactions"): a file's
//! (open, file actions, paths, then AI and agents, then Git), a folder's
//! (create in it, search in it, its own actions, then ask about it), the
//! empty area's (the project folder) and several items' at once. Only what
//! applies is listed: nothing that changes files on an SSH host, Git only
//! in a repository.

use std::path::{Path, PathBuf};

use dove_git::ChangeKind;
use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::{FileTree, TreeEvent};
use crate::{
    chrome::confirm::Confirm,
    kit::{MenuItem, Role},
    panes::agents_panel::{self, CodeRef},
    project::NoticeLevel,
    workspace::notify,
};

/// The keys the Files block binds to `action`, as menus print them (⌘ X
/// on macOS); blank when it has none.
fn keys(action: &dyn Action, cx: &App) -> SharedString {
    crate::palette::keys_for(action, cx).unwrap_or_default()
}

/// A row that runs `run` on the tree.
fn item(
    this: &WeakEntity<FileTree>,
    label: &'static str,
    run: impl Fn(&mut FileTree, &mut Window, &mut Context<FileTree>) + 'static,
) -> MenuItem {
    let this = this.clone();
    MenuItem::new(label).on_select(move |window, cx| {
        let _ = this.update(cx, |this, cx| run(this, window, cx));
    })
}

/// The file reference agents get for `path`: the whole file or folder.
fn code_ref(path: &Path) -> CodeRef {
    CodeRef { path: path.to_path_buf(), lines: None, text: None }
}

/// `path`'s name, for prompts.
fn name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

impl FileTree {
    /// The menu of a right-click on row `path` (a folder when `is_dir`), or
    /// on the empty area (`None`).
    pub(super) fn menu_items(&self, clicked: Option<(PathBuf, bool)>, cx: &Context<Self>) -> Vec<MenuItem> {
        let this = &cx.weak_entity();
        match clicked {
            None => self.area_menu(this, cx),
            Some((path, _)) if self.selection.len() > 1 && self.selection.contains(&path) => self.many_menu(this, cx),
            Some((path, true)) => self.folder_menu(this, path, cx),
            Some((path, false)) => self.file_menu(this, path, cx),
        }
    }

    fn file_menu(&self, this: &WeakEntity<FileTree>, path: PathBuf, cx: &App) -> Vec<MenuItem> {
        let read_only = self.read_only(cx);
        let status = self.statuses.get(&path).copied();
        let folder = path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.root(cx));
        let mut items = vec![{
            let path = path.clone();
            item(this, "Open to the side", move |this, window, cx| this.open_to_side(path.clone(), window, cx))
                .kbd(keys(&super::OpenToSide, cx))
        }];
        if status.is_some() || self.file_marks.contains_key(&path) {
            let path = path.clone();
            items.push(item(this, "Open changes", move |this, window, cx| this.open_changes(path.clone(), window, cx)).detail("diff"));
        }
        // A program or library (its first bytes say so): the Binary view.
        if !crate::remote::is_remote(&path) && dove_binary::sniff::probe(&path).ok().flatten().is_some() {
            let path = path.clone();
            items.push(
                MenuItem::new("Open in Binary")
                    .icon(IconName::Binary)
                    .kbd(keys(&crate::actions::OpenFileInBinary, cx))
                    .on_select(move |window, cx| window.dispatch_action(Box::new(crate::binary::OpenInBinary { path: path.clone() }), cx)),
            );
        }
        if !read_only {
            let (new, rename, duplicate, delete) = (folder.clone(), path.clone(), path.clone(), path.clone());
            items.extend([
                MenuItem::separator(),
                item(this, "New file…", move |this, window, cx| this.start_new(new.clone(), false, window, cx)),
                item(this, "Rename", move |this, window, cx| this.start_rename(rename.clone(), false, window, cx)).kbd("F2"),
                item(this, "Duplicate", move |this, window, cx| this.duplicate(duplicate.clone(), false, window, cx)),
                item(this, "Delete", move |this, window, cx| this.delete(vec![(delete.clone(), false)], window, cx))
                    .kbd(crate::palette::keys_for(&super::DeleteEntry, cx).unwrap_or_default()),
            ]);
            items.push(MenuItem::separator());
            items.extend(self.clip_items(this, vec![path.clone()], cx));
            items.push(self.paste_item(this, folder.clone(), cx));
        }
        items.push(MenuItem::separator());
        items.extend(self.path_items(this, &path, false, cx));
        if !read_only {
            let shown = path.clone();
            items.push(MenuItem::new("Show in folder").on_select(move |_, cx| cx.reveal_path(&shown)));
            let dir = folder.clone();
            items.push(item(this, "Open terminal here", move |this, window, cx| this.open_terminal(dir.clone(), window, cx)));
        }
        items.push(MenuItem::separator());
        let (chat, ask) = (path.clone(), path.clone());
        items.extend([
            MenuItem::new("Add to chat").icon(IconName::Plus).on_select(move |window, cx| {
                agents_panel::add_context(code_ref(&chat), window, cx);
            }),
            MenuItem::new("Ask AI about this file").ai().on_select(move |window, cx| {
                let prompt = format!("Explain {}: what it does, its main parts and how the rest of the project uses it.", name(&ask));
                agents_panel::ask(prompt, Some(code_ref(&ask)), window, cx);
            }),
            MenuItem::new("Give to an agent").icon(IconName::Bot).submenu(give_items(&path)),
        ]);
        if self.deps.project.read(cx).git_root().is_some() && !read_only {
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Git").submenu(self.git_items(this, &path, status)));
        }
        items
    }

    fn folder_menu(&self, this: &WeakEntity<FileTree>, path: PathBuf, cx: &App) -> Vec<MenuItem> {
        let read_only = self.read_only(cx);
        let mut items = Vec::new();
        if !read_only {
            let (file, folder) = (path.clone(), path.clone());
            items.extend([
                item(this, "New file…", move |this, window, cx| this.start_new(file.clone(), false, window, cx))
                    .kbd(keys(&super::NewFile, cx)),
                item(this, "New folder…", move |this, window, cx| this.start_new(folder.clone(), true, window, cx)),
                MenuItem::separator(),
            ]);
        }
        let search = path.clone();
        items.push(
            item(this, "Find in folder…", move |_, _, cx| cx.emit(TreeEvent::SearchIn(search.clone())))
                .icon(IconName::Search)
                .kbd(keys(&super::SearchInFolder, cx)),
        );
        items.push(item(this, "Collapse all", |this, _, cx| this.collapse_all(cx)));
        if !read_only {
            let dir = path.clone();
            items.push(item(this, "Open terminal here", move |this, window, cx| this.open_terminal(dir.clone(), window, cx)));
        }
        items.push(MenuItem::separator());
        if !read_only {
            let (rename, delete) = (path.clone(), path.clone());
            items.extend(self.clip_items(this, vec![path.clone()], cx));
            items.push(self.paste_item(this, path.clone(), cx));
            items.extend([
                item(this, "Rename", move |this, window, cx| this.start_rename(rename.clone(), true, window, cx)).kbd("F2"),
                item(this, "Delete", move |this, window, cx| this.delete(vec![(delete.clone(), true)], window, cx))
                    .kbd(crate::palette::keys_for(&super::DeleteEntry, cx).unwrap_or_default()),
            ]);
        }
        let copy = path.clone();
        items.push(item(this, "Copy path", move |this, _, cx| this.copy_paths(std::slice::from_ref(&copy), false, cx)));
        items.push(MenuItem::separator());
        let (explain, task) = (path.clone(), path);
        let relative = self.deps.project.read(cx).relative(&explain).unwrap_or_else(|| name(&explain));
        items.extend([
            MenuItem::new("Explain this folder").ai().on_select(move |window, cx| {
                let prompt = format!("Explain the folder {relative}: what it is for, its main parts and how they fit together.");
                agents_panel::ask(prompt, Some(code_ref(&explain)), window, cx);
            }),
            MenuItem::new("New task in this folder…").icon(IconName::Plus).on_select(move |window, cx| {
                agents_panel::new_task_with(vec![code_ref(&task)], window, cx);
            }),
        ]);
        items
    }

    /// The empty area's menu: the project folder.
    fn area_menu(&self, this: &WeakEntity<FileTree>, cx: &App) -> Vec<MenuItem> {
        let root = self.root(cx);
        let mut items = Vec::new();
        if !self.read_only(cx) {
            let (file, folder) = (root.clone(), root.clone());
            items.extend([
                item(this, "New file…", move |this, window, cx| this.start_new(file.clone(), false, window, cx))
                    .kbd(keys(&super::NewFile, cx)),
                item(this, "New folder…", move |this, window, cx| this.start_new(folder.clone(), true, window, cx)),
                self.paste_item(this, root.clone(), cx),
                MenuItem::separator(),
            ]);
        }
        let search = root.clone();
        items.push(
            item(this, "Find in folder…", move |_, _, cx| cx.emit(TreeEvent::SearchIn(search.clone())))
                .icon(IconName::Search)
                .kbd(keys(&super::SearchInFolder, cx)),
        );
        items.push(item(this, "Collapse all", |this, _, cx| this.collapse_all(cx)));
        let copy = root.clone();
        items.push(item(this, "Copy path", move |this, _, cx| this.copy_paths(std::slice::from_ref(&copy), false, cx)));
        if !self.read_only(cx) {
            let (shown, dir) = (root.clone(), root);
            items.push(MenuItem::new("Show in folder").on_select(move |_, cx| cx.open_with_system(&shown)));
            items.push(item(this, "Open terminal here", move |this, window, cx| this.open_terminal(dir.clone(), window, cx)));
        }
        items
    }

    /// Several items picked: what applies to all of them.
    fn many_menu(&self, this: &WeakEntity<FileTree>, cx: &App) -> Vec<MenuItem> {
        let picked = self.selected_entries();
        let paths: Vec<PathBuf> = picked.iter().map(|(path, _)| path.clone()).collect();
        let mut items = vec![MenuItem::header(format!("{} items", picked.len()), None)];
        if !self.read_only(cx) {
            items.extend(self.clip_items(this, paths.clone(), cx));
            items.push(
                item(this, "Delete", move |this, window, cx| this.delete(picked.clone(), window, cx))
                    .kbd(crate::palette::keys_for(&super::DeleteEntry, cx).unwrap_or_default()),
            );
            items.push(MenuItem::separator());
        }
        let (absolute, relative, chat) = (paths.clone(), paths.clone(), paths);
        items.extend([
            item(this, "Copy paths", move |this, _, cx| this.copy_paths(&absolute, false, cx)).kbd(keys(&super::CopyPath, cx)),
            item(this, "Copy relative paths", move |this, _, cx| this.copy_paths(&relative, true, cx)),
            MenuItem::separator(),
            MenuItem::new("Add to chat").icon(IconName::Plus).on_select(move |window, cx| {
                for path in &chat {
                    agents_panel::add_context(code_ref(path), window, cx);
                }
            }),
        ]);
        items
    }

    /// Cut and Copy of `paths`, for Paste.
    fn clip_items(&self, this: &WeakEntity<FileTree>, paths: Vec<PathBuf>, cx: &App) -> [MenuItem; 2] {
        let cut = paths.clone();
        [
            item(this, "Cut", move |this, _, cx| this.clip(cut.clone(), true, cx)).kbd(keys(&super::CutEntries, cx)),
            item(this, "Copy", move |this, _, cx| this.clip(paths.clone(), false, cx)).kbd(keys(&super::CopyEntries, cx)),
        ]
    }

    /// Paste into `folder` what was cut or copied (off until something was).
    fn paste_item(&self, this: &WeakEntity<FileTree>, folder: PathBuf, cx: &App) -> MenuItem {
        item(this, "Paste", move |this, window, cx| this.paste_into(folder.clone(), window, cx))
            .kbd(keys(&super::PasteEntries, cx))
            .disabled(!self.can_paste(cx))
    }

    /// Copy path, and Copy relative path for an item inside the folder.
    fn path_items(&self, this: &WeakEntity<FileTree>, path: &Path, folder: bool, cx: &App) -> Vec<MenuItem> {
        let absolute = path.to_path_buf();
        let mut items =
            vec![item(this, "Copy path", move |this, _, cx| this.copy_paths(std::slice::from_ref(&absolute), false, cx)).kbd(if folder {
                SharedString::default()
            } else {
                keys(&super::CopyPath, cx)
            })];
        if self.deps.project.read(cx).relative(path).is_some() {
            let relative = path.to_path_buf();
            items.push(item(this, "Copy relative path", move |this, _, cx| this.copy_paths(std::slice::from_ref(&relative), true, cx)));
        }
        items
    }

    /// The Git submenu of a file in `status`.
    fn git_items(&self, this: &WeakEntity<FileTree>, path: &Path, status: Option<ChangeKind>) -> Vec<MenuItem> {
        let staged = self.staged.contains(path);
        let mut items = Vec::new();
        if status.is_some() {
            let (stage, discard, open) = (path.to_path_buf(), path.to_path_buf(), path.to_path_buf());
            items.push(if staged {
                item(this, "Unstage", move |this, window, cx| this.git_stage(stage.clone(), false, window, cx))
            } else {
                item(this, "Stage", move |this, window, cx| this.git_stage(stage.clone(), true, window, cx))
            });
            items.push(item(this, "Discard changes…", move |this, window, cx| this.git_discard(discard.clone(), window, cx)));
            items.push(item(this, "Open changes", move |this, window, cx| this.open_changes(open.clone(), window, cx)));
        }
        let history = path.to_path_buf();
        items.push(MenuItem::new("File history").on_select(move |window, cx| {
            crate::pages::changes::show_history(&history, None, window, cx);
        }));
        items
    }

    /// Open the Changes view on `path`'s diff.
    pub(super) fn open_changes(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        window.defer(cx, move |window, cx| crate::pages::changes::reveal_file(&path, None, window, cx));
    }

    /// Stage or unstage `path`.
    fn git_stage(&self, path: PathBuf, stage: bool, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.deps.project.clone();
        let Some(root) = project.read(cx).git_root().map(Path::to_path_buf) else {
            return;
        };
        let Some(relative) = project.read(cx).git_relative(&path) else {
            return;
        };
        let work = cx
            .background_executor()
            .spawn(async move { if stage { dove_git::stage(&root, &[relative]) } else { dove_git::unstage(&root, &[relative]) } });
        cx.spawn_in(window, async move |_, cx| {
            let result = work.await;
            let _ = cx.update(|window, cx| {
                if let Err(err) = result {
                    notify(window, cx, NoticeLevel::Error, format!("Git: {err:#}"));
                }
                project.update(cx, |project, cx| project.refresh_git(cx));
            });
        })
        .detach();
    }

    /// Ask, then put `path` back as the last commit has it.
    fn git_discard(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.deps.project.clone();
        let Some(root) = project.read(cx).git_root().map(Path::to_path_buf) else {
            return;
        };
        let Some(relative) = project.read(cx).git_relative(&path) else {
            return;
        };
        let untracked = matches!(self.statuses.get(&path), Some(ChangeKind::Untracked | ChangeKind::Added));
        let detail = if untracked {
            "It is new: discarding deletes it, and that can't be undone."
        } else {
            "It goes back to how the last commit has it. That can't be undone."
        };
        let answer = Confirm::new(format!("Discard the changes to {}?", name(&path)))
            .detail(detail)
            .danger("Discard")
            .cancel("Cancel")
            .ask(window, cx);
        cx.spawn_in(window, async move |_, cx| {
            if answer.await != Some(0) {
                return;
            }
            let result = cx.background_executor().spawn(async move { dove_git::restore(&root, "HEAD", &[relative]) }).await;
            let _ = cx.update(|window, cx| {
                if let Err(err) = result {
                    notify(window, cx, NoticeLevel::Error, format!("Couldn't discard: {err:#}"));
                }
                project.update(cx, |project, cx| {
                    project.refresh_git(cx);
                    project.reindex(cx);
                });
            });
        })
        .detach();
    }
}

/// "Give to an agent": a task for a Worker, a Reviewer or a Tester about
/// the file.
fn give_items(path: &Path) -> Vec<MenuItem> {
    let jobs = [
        (Role::Worker, "Worker: change it…", None),
        (Role::Reviewer, "Reviewer: review it", Some("Review {name}: what could break, what is unclear, what is missing.")),
        (Role::Tester, "Tester: test it", Some("Write and run tests for {name}, covering what it does and its edge cases.")),
    ];
    jobs.into_iter()
        .map(|(role, label, prompt)| {
            let path = path.to_path_buf();
            MenuItem::new(label).role(role).on_select(move |window, cx| match prompt {
                Some(prompt) => agents_panel::ask(prompt.replace("{name}", &name(&path)), Some(code_ref(&path)), window, cx),
                // What to change is the user's to say.
                None => agents_panel::new_task_with(vec![code_ref(&path)], window, cx),
            })
        })
        .collect()
}
