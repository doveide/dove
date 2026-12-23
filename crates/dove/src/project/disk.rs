//! What happens on disk under the project's folder, for its file index
//! ([`super::Project::files`]). A watcher reports the files and folders that
//! appear, go or are renamed, leaving out `.git` and what git ignores (a
//! build's output), and [`changes_listing`] tells which of them the index no
//! longer matches: saving a file the index has changes nothing.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use ignore::{
    Match,
    gitignore::{Gitignore, GitignoreBuilder},
};
use notify::{EventKind, RecursiveMode, Watcher as _, event::ModifyKind};

/// A path the watcher saw, relative to the root with `/` separators; `None`
/// when the system lost track and anything may have changed.
pub(super) type Seen = Option<String>;

/// Watch everything under `root`, sending what [`Filter::reports`] to
/// `seen`, setting `git_dirty` whenever git metadata or a non-ignored
/// worktree file changes, and marking modified paths in `trigrams`; `None`
/// when the system won't (the log says why).
pub(super) fn watch(
    root: PathBuf,
    git_root: Option<PathBuf>,
    seen: smol::channel::Sender<Seen>,
    git_dirty: Arc<AtomicBool>,
    trigrams: Arc<super::trigram::TrigramTracker>,
) -> Option<notify::RecommendedWatcher> {
    // macOS names the paths it reports as they really are (`/private/tmp`
    // for `/tmp`).
    let canonical = root.canonicalize().ok();
    let mut filter = Filter::new(root.clone(), git_root);
    let watched = root.clone();
    let handler = move |event: notify::Result<notify::Event>| {
        let event = match event {
            Ok(event) if !event.need_rescan() => event,
            Ok(_) => {
                git_dirty.store(true, Ordering::Release);
                trigrams.mark_all_dirty();
                let _ = seen.try_send(None);
                return;
            }
            Err(err) => {
                log::debug!("watching {}: {err}", watched.display());
                git_dirty.store(true, Ordering::Release);
                trigrams.mark_all_dirty();
                let _ = seen.try_send(None);
                return;
            }
        };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        for path in &event.paths {
            let relative = dove_git::relative_path(&watched, path)
                .or_else(|| canonical.as_deref().and_then(|canonical| dove_git::relative_path(canonical, path)));
            let Some(relative) = relative else { continue };
            if filter.affects_git(&event.kind, &relative) {
                git_dirty.store(true, Ordering::Release);
            }
            if filter.affects_content(&event.kind, &relative) {
                trigrams.mark_dirty(&relative);
            }
            if filter.reports(&event.kind, &relative) {
                let _ = seen.try_send(Some(relative));
            }
        }
    };
    let mut watcher =
        notify::recommended_watcher(handler).inspect_err(|err| log::warn!("can't watch {} for new files: {err}", root.display())).ok()?;
    watcher
        .watch(&root, RecursiveMode::Recursive)
        .inspect_err(|err| log::warn!("can't watch {} for new files: {err}", root.display()))
        .ok()?;
    Some(watcher)
}

/// Which events can change the index: a file or folder that appeared, went
/// or was renamed, outside `.git` and not ignored by git, or a `.gitignore`.
struct Filter {
    root: PathBuf,
    /// Where `.gitignore` files are read up to: the repository's top when
    /// the root is inside it. `None`: not a repository, where the index
    /// leaves nothing out for git either.
    top: Option<PathBuf>,
    /// Each folder's `.gitignore` (empty when it has none), read when first
    /// needed and forgotten when one changes.
    folders: HashMap<PathBuf, Gitignore>,
    /// `.git/info/exclude`.
    exclude: Gitignore,
    /// The user's global ignore file.
    global: Gitignore,
}

impl Filter {
    fn new(root: PathBuf, git_root: Option<PathBuf>) -> Self {
        let (exclude, global) = match &git_root {
            Some(git_root) => {
                let mut exclude = GitignoreBuilder::new(git_root);
                let _ = exclude.add(git_root.join(".git").join("info").join("exclude"));
                (exclude.build().unwrap_or_else(|_| Gitignore::empty()), Gitignore::global().0)
            }
            None => (Gitignore::empty(), Gitignore::empty()),
        };
        let top = git_root.map(|git_root| if root.starts_with(&git_root) { git_root } else { root.clone() });
        Self { root, top, folders: HashMap::new(), exclude, global }
    }

    /// Whether `kind` at `relative` can change `git status` or branch state:
    /// `.git` ref/index/HEAD/config updates (excluding transient `.lock` and
    /// object writes) or any non-ignored worktree modification.
    fn affects_git(&mut self, kind: &EventKind, relative: &str) -> bool {
        if matches!(kind, EventKind::Access(_)) {
            return false;
        }
        if let Some(git_rel) = relative.strip_prefix(".git/") {
            if git_rel.ends_with(".lock") || git_rel.starts_with("objects/") || git_rel.starts_with("logs/") {
                return false;
            }
            return git_rel == "HEAD"
                || git_rel == "index"
                || git_rel == "packed-refs"
                || git_rel == "config"
                || git_rel.starts_with("refs/");
        }
        if relative == ".git" || relative.split('/').any(|part| part == ".git") {
            return false;
        }
        !self.ignored(relative)
    }

    /// Whether `kind` at `relative` can change indexed file content (any
    /// non-ignored worktree file creation, removal, rename, or data edit).
    fn affects_content(&mut self, kind: &EventKind, relative: &str) -> bool {
        if relative == ".git" || relative.split('/').any(|part| part == ".git") {
            return false;
        }
        let writes = matches!(
            kind,
            EventKind::Create(_)
                | EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any | ModifyKind::Other)
                | EventKind::Any
                | EventKind::Other
        );
        writes && !self.ignored(relative)
    }

    /// Whether `kind` at `relative` (to the root, `/` separators) is worth
    /// checking the index against.
    fn reports(&mut self, kind: &EventKind, relative: &str) -> bool {
        if relative.split('/').any(|part| part == ".git") || matches!(kind, EventKind::Access(_)) {
            return false;
        }
        let gitignore = relative.rsplit('/').next() == Some(".gitignore");
        let moves = matches!(
            kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)) | EventKind::Any | EventKind::Other
        );
        if !(moves || gitignore) || self.ignored(relative) {
            return false;
        }
        if gitignore {
            // What git ignores changed, and the index's files with it.
            self.folders.clear();
        }
        true
    }

    /// Whether git ignores `relative`, or a folder it is in.
    fn ignored(&mut self, relative: &str) -> bool {
        if self.top.is_none() {
            return false;
        }
        let parts: Vec<&str> = relative.split('/').collect();
        let mut path = self.root.clone();
        for (ix, part) in parts.iter().enumerate() {
            let folder = path.clone();
            path.push(part);
            let is_dir = ix + 1 < parts.len() || path.is_dir();
            if self.ignores(&folder, &path, is_dir) {
                return true;
            }
        }
        false
    }

    /// Whether git ignores `path` in `folder`, by the `.gitignore` files from
    /// `folder` up (the nearest decides), then `.git/info/exclude`, then the
    /// global one, as the index's walk reads them.
    fn ignores(&mut self, folder: &Path, path: &Path, is_dir: bool) -> bool {
        let Some(top) = &self.top else { return false };
        for dir in folder.ancestors().take_while(|dir| dir.starts_with(top)) {
            let gitignore = self.folders.entry(dir.to_path_buf()).or_insert_with(|| Gitignore::new(dir.join(".gitignore")).0);
            match gitignore.matched(path, is_dir) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => return false,
                Match::None => {}
            }
        }
        match self.exclude.matched(path, is_dir) {
            Match::Ignore(_) => true,
            Match::Whitelist(_) => false,
            Match::None => self.global.matched(path, is_dir).is_ignore(),
        }
    }
}

/// Whether what was seen at `relative` leaves `files` (sorted, as the index
/// keeps them) out of date: a file it doesn't list, a folder none of its
/// files is in, or a listed file or folder that is gone.
pub(super) fn changes_listing(root: &Path, files: &[String], relative: &str) -> bool {
    let listed_file = files.binary_search_by(|file| file.as_str().cmp(relative)).is_ok();
    let prefix = format!("{relative}/");
    let at = files.partition_point(|file| file.as_str() < prefix.as_str());
    let listed_folder = files.get(at).is_some_and(|file| file.starts_with(&prefix));
    match std::fs::symlink_metadata(root.join(relative)) {
        Ok(meta) if meta.is_file() => !listed_file,
        Ok(meta) if meta.is_dir() => !listed_folder,
        // Gone, or a link now (the index lists no links).
        _ => listed_file || listed_folder,
    }
}

#[cfg(test)]
mod tests {
    use notify::event::{CreateKind, DataChange, RemoveKind, RenameMode};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dove-disk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn only_files_that_come_go_or_move_outside_what_git_ignores_are_reported() {
        let root = scratch("filter");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("target").join("debug")).unwrap();
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(root.join(".gitignore"), "/target\n*.log\n").unwrap();
        std::fs::write(root.join("web").join(".gitignore"), "!keep.log\n").unwrap();
        let mut filter = Filter::new(root.clone(), Some(root.clone()));
        let created = EventKind::Create(CreateKind::File);
        let saved = EventKind::Modify(ModifyKind::Data(DataChange::Content));

        assert!(filter.reports(&created, "src/new.rs"));
        assert!(filter.reports(&EventKind::Remove(RemoveKind::File), "src/old.rs"));
        assert!(filter.reports(&EventKind::Modify(ModifyKind::Name(RenameMode::To)), "src/moved.rs"));
        // Saving a file in place lists nothing new.
        assert!(!filter.reports(&saved, "src/main.rs"));
        // git's own files and a build's output.
        assert!(!filter.reports(&created, ".git/index.lock"));
        assert!(!filter.reports(&created, "target/debug/app"));
        assert!(!filter.reports(&created, "build.log"));
        // The nearest `.gitignore` decides.
        assert!(filter.reports(&created, "web/keep.log"));
        // Editing what git ignores changes the index.
        assert!(filter.reports(&saved, ".gitignore"));

        // Outside a repository, `.gitignore` leaves nothing out of the index.
        let mut plain = Filter::new(root.clone(), None);
        assert!(plain.reports(&created, "target/debug/app"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn git_dirty_tracks_refs_index_and_non_ignored_edits_only() {
        let root = scratch("git-dirty");
        std::fs::create_dir_all(root.join(".git").join("refs").join("heads")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join(".gitignore"), "/target\n").unwrap();
        let mut filter = Filter::new(root.clone(), Some(root.clone()));
        let saved = EventKind::Modify(ModifyKind::Data(DataChange::Content));

        assert!(filter.affects_git(&saved, "src/main.rs"));
        assert!(filter.affects_git(&saved, ".git/HEAD"));
        assert!(filter.affects_git(&saved, ".git/index"));
        assert!(filter.affects_git(&saved, ".git/refs/heads/main"));
        assert!(!filter.affects_git(&saved, ".git/index.lock"));
        assert!(!filter.affects_git(&saved, ".git/objects/ab/1234"));
        assert!(!filter.affects_git(&saved, "target/app.exe"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn content_dirty_tracks_non_ignored_writes_and_skips_metadata_and_git() {
        let root = scratch("content-dirty");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join(".gitignore"), "/target\n").unwrap();
        let mut filter = Filter::new(root.clone(), Some(root.clone()));
        let saved = EventKind::Modify(ModifyKind::Data(DataChange::Content));
        let meta = EventKind::Modify(ModifyKind::Metadata(notify::event::MetadataKind::Any));

        assert!(filter.affects_content(&saved, "src/main.rs"));
        assert!(filter.affects_content(&EventKind::Create(CreateKind::File), "src/new.rs"));
        assert!(filter.affects_content(&EventKind::Remove(RemoveKind::File), "src/old.rs"));
        assert!(!filter.affects_content(&meta, "src/main.rs"));
        assert!(!filter.affects_content(&saved, ".git/index"));
        assert!(!filter.affects_content(&saved, "target/app.exe"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_listing_changes_for_new_and_gone_files_not_for_a_saved_one() {
        let root = scratch("listing");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("src").join("main.rs"), "").unwrap();
        std::fs::write(root.join("src").join("new.rs"), "").unwrap();
        let files = vec!["gone.rs".to_owned(), "old/a.rs".to_owned(), "src/main.rs".to_owned()];

        assert!(!changes_listing(&root, &files, "src/main.rs"));
        assert!(!changes_listing(&root, &files, "src"));
        assert!(changes_listing(&root, &files, "src/new.rs"));
        assert!(changes_listing(&root, &files, "docs"));
        assert!(changes_listing(&root, &files, "gone.rs"));
        assert!(changes_listing(&root, &files, "old"));
        // A temporary file that came and went.
        assert!(!changes_listing(&root, &files, "src/.main.rs.swp"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
