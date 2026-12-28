//! An isolated worker's held change as a change set: its copy of the
//! project against the tree it started from. Reading the copy rather than
//! the worker's transcript also sees what it changed through the shell.
//!
//! In a repository the copy is a git worktree whose base commit holds the
//! lead's tree as it was when the worker started (`dove_agent::isolation`
//! records it in `<worker>.json` beside the copy). The comparison is that
//! commit against everything in the copy, staged first as isolation itself
//! stages it, with the worker's build folder left out. Elsewhere the copy is
//! a plain folder: the files isolation found changed are compared with the
//! lead's as they are now.

use std::{
    fs,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, bail};
use dove_agent::isolation::{self, HeldMerge};
use dove_git::compare::{self, Side};
use gpui_kit::{Context, SharedString, Task, WeakEntity};

use crate::agents::AgentSession;

use super::{
    Actions, ChangeSet, ChangeSetEvent, FileDraft, FileId, FileStatus, GONE, LoadState, Loaded, Origin, TextSource,
    git::{disk_stamp, drafts, relative_paths, short},
};

/// The worker's own build folder inside its copy (isolation's
/// `CARGO_TARGET_DIR`): never part of its change.
const WORKER_TARGET_DIR: &str = ".flock-target";

/// A worker's kept copy as the source of a change set.
pub(super) struct HeldOrigin {
    /// Flock's configuration folder and the session's id: how isolation
    /// names the held change to merge or discard it.
    agent_dir: PathBuf,
    session: Arc<str>,
    worker: Arc<str>,
    /// The lead's session: merged, the worker's edits join its change.
    lead: WeakEntity<AgentSession>,
    /// The tree the change merges into.
    main: PathBuf,
    /// The worker's copy of it.
    copy: Arc<Path>,
    /// `<worker>.json`: how the copy was made.
    sidecar: PathBuf,
    /// The files isolation found changed, relative with `/`.
    files: Arc<[String]>,
    /// Merged or discarded: the copy is gone.
    settled: Option<HeldEnd>,
}

/// What became of a held change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeldEnd {
    Merged,
    Discarded,
}

impl HeldOrigin {
    /// The work that reads the held change, for a background thread; `None`
    /// once it was merged or discarded.
    pub(super) fn job(&self) -> Option<Box<dyn FnOnce() -> anyhow::Result<Loaded> + Send>> {
        if self.settled.is_some() {
            return None;
        }
        let (worker, main, copy) = (self.worker.clone(), self.main.clone(), self.copy.clone());
        let (sidecar, files) = (self.sidecar.clone(), self.files.clone());
        Some(Box::new(move || load(&worker, &main, &copy, &sidecar, &files)))
    }
}

/// How a kept copy was made.
#[derive(Debug, PartialEq, Eq)]
enum Kept {
    /// A git worktree; `base` is the commit the worker started from.
    Worktree { base: String },
    /// A copy of the folder.
    Folder,
}

/// Read how the copy was made from isolation's description of it.
fn kept(sidecar: &Path) -> anyhow::Result<Kept> {
    let text = fs::read(sidecar).with_context(|| format!("reading {}", sidecar.display()))?;
    let described: serde_json::Value = serde_json::from_slice(&text).with_context(|| format!("{} is unreadable", sidecar.display()))?;
    if let Some(base) = described.pointer("/kind/Git/base").and_then(serde_json::Value::as_str) {
        return Ok(Kept::Worktree { base: base.to_owned() });
    }
    if described.pointer("/kind/Copy").is_some() {
        return Ok(Kept::Folder);
    }
    bail!("{} does not say how the copy was made", sidecar.display())
}

/// Read `worker`'s held change: its `copy` against what it started from.
fn load(worker: &Arc<str>, main: &Path, copy: &Arc<Path>, sidecar: &Path, files: &[String]) -> anyhow::Result<Loaded> {
    let title = format!("{worker}'s change");
    let (against, mut found) = match kept(sidecar)? {
        Kept::Worktree { base } => {
            dove_git::stage_all_except(copy, WORKER_TARGET_DIR)?;
            let (old, new) = (Side::Revision(base.clone()), Side::Index);
            let paths = compare::compare(copy, &old, &new)?;
            let mut found = drafts(copy, &paths, &old, &new);
            for draft in &mut found {
                // The index was just made from the copy's files: they are
                // what a write changes.
                draft.disk = Some(copy.join(&draft.display));
            }
            (format!("your tree when it started ({})", short(&base)), found)
        }
        Kept::Folder => {
            let found = files
                .iter()
                .filter_map(|relative| {
                    let (ours, theirs) = (main.join(relative), copy.join(relative));
                    let status = match (ours.is_file(), theirs.is_file()) {
                        (false, true) => FileStatus::Added,
                        (true, false) => FileStatus::Deleted,
                        (true, true) => FileStatus::Modified,
                        (false, false) => return None,
                    };
                    let mut hasher = DefaultHasher::new();
                    (disk_stamp(&ours), disk_stamp(&theirs)).hash(&mut hasher);
                    let on_disk = |path: &Path| if path.is_file() { TextSource::Disk(path.to_path_buf()) } else { TextSource::Missing };
                    Some(FileDraft {
                        old_path: ours.is_file().then(|| ours.clone()),
                        new_path: theirs.is_file().then(|| theirs.clone()),
                        display: relative.clone(),
                        old_display: None,
                        status,
                        agents: Vec::new(),
                        editing: None,
                        old: on_disk(&ours),
                        new: on_disk(&theirs),
                        disk: Some(theirs),
                        signature: hasher.finish(),
                    })
                })
                .collect();
            ("your tree as it is now".to_string(), found)
        }
    };
    for draft in &mut found {
        draft.agents = vec![worker.clone()];
    }
    Ok(Loaded { title, against, drafts: found, paired: None })
}

impl ChangeSet {
    /// `held`, a change of `session` kept for the user (one of
    /// `isolation::held_merges(agent_dir, session)`), `lead`'s worker's.
    /// Keep merges it into the tree it waits for and Undo throws it away,
    /// as the orchestration view's Merge and Discard do.
    pub fn held(agent_dir: PathBuf, session: Arc<str>, held: &HeldMerge, lead: WeakEntity<AgentSession>, cx: &mut Context<Self>) -> Self {
        let origin = HeldOrigin {
            agent_dir,
            session,
            worker: held.worker.as_str().into(),
            lead,
            main: held.root.clone(),
            copy: Arc::from(held.copy.as_path()),
            sidecar: held.patch.with_extension("json"),
            files: held.files.clone().into(),
            settled: None,
        };
        let title = format!("{}'s change", held.worker);
        let mut this =
            Self::new(Origin::Held(origin), Actions::KeepUndo, LoadState::Loading, title, "your tree when it started".to_string());
        this.reload(cx);
        this
    }

    /// What became of the change when nothing is left of it to review: an
    /// isolated worker's held change merged into the tree or thrown away
    /// (a heading and a line); `None` while it is there.
    pub fn closed(&self) -> Option<(&'static str, SharedString)> {
        let Origin::Held(origin) = &self.origin else {
            return None;
        };
        Some(match origin.settled? {
            HeldEnd::Merged => ("Merged", format!("{}'s change is in your tree now.", origin.worker).into()),
            HeldEnd::Discarded => ("Discarded", format!("{}'s change was thrown away with its copy.", origin.worker).into()),
        })
    }

    /// Merge or discard the whole held change with `work`, off the UI
    /// thread; done, the copy is gone and the set is empty.
    fn settle_held(
        &mut self,
        end: HeldEnd,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        let work = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            if result.is_ok() {
                let _ = this.update(cx, |this, cx| {
                    if let Origin::Held(origin) = &mut this.origin {
                        origin.settled = Some(end);
                        let worker = origin.worker.clone();
                        match end {
                            HeldEnd::Merged => {
                                let _ = origin.lead.update(cx, |lead, cx| lead.worker_merged(&worker, cx));
                            }
                            HeldEnd::Discarded => {
                                let _ = origin.lead.update(cx, |lead, cx| lead.worker_discarded(&worker, cx));
                            }
                        }
                    }
                    this.loading = None;
                    this.set_files(Vec::new(), cx);
                    cx.emit(ChangeSetEvent::Described);
                });
            }
            result.map_err(SharedString::from)
        })
    }

    pub(super) fn keep_held(&mut self, file: Option<FileId>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let Origin::Held(origin) = &self.origin else {
            return Task::ready(Err(GONE.into()));
        };
        if file.is_some() {
            return Task::ready(Err(format!("{}'s change merges as a whole.", origin.worker).into()));
        }
        let (agent_dir, session, worker) = (origin.agent_dir.clone(), origin.session.clone(), origin.worker.clone());
        self.settle_held(HeldEnd::Merged, move || isolation::merge_held(&agent_dir, &session, &worker).map(|_| ()), cx)
    }

    pub(super) fn undo_held(&mut self, file: Option<FileId>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let Origin::Held(origin) = &self.origin else {
            return Task::ready(Err(GONE.into()));
        };
        let Some(id) = file else {
            let (agent_dir, session, worker) = (origin.agent_dir.clone(), origin.session.clone(), origin.worker.clone());
            return self.settle_held(HeldEnd::Discarded, move || isolation::discard_held(&agent_dir, &session, &worker), cx);
        };
        // One file: back, in the copy, to what the worker started from.
        let paths = match self.acted_on(Some(id)) {
            Ok(files) => relative_paths(&files),
            Err(err) => return Task::ready(Err(err)),
        };
        let (copy, sidecar) = (origin.copy.clone(), origin.sidecar.clone());
        self.act(
            move || match kept(&sidecar).map_err(|err| format!("{err:#}"))? {
                Kept::Worktree { base } => dove_git::restore(&copy, &base, &paths).map_err(|err| format!("{err:#}")),
                Kept::Folder => Err("A copied folder's change can only be undone whole.".to_string()),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::git::tests::{commit_all, scratch, shown};
    use core::prelude::v1::test;

    #[test]
    fn a_held_worktree_shows_what_the_worker_changed_since_its_base() {
        let main = scratch("held-main");
        fs::write(main.join("a.rs"), "one\ntwo\n").unwrap();
        fs::write(main.join("gone.rs"), "bye\n").unwrap();
        commit_all(&main, "the project");

        // As isolation makes it: a detached worktree with the lead's
        // uncommitted tree committed on top as the base.
        let copy = main.with_file_name(format!("{}-copy", main.file_name().unwrap().to_string_lossy()));
        let _ = fs::remove_dir_all(&copy);
        dove_git::worktree::add_detached(&main, &copy, "HEAD", true).unwrap();
        fs::write(copy.join("lead.rs"), "the lead's uncommitted file\n").unwrap();
        let base = commit_all(&copy, "Flock: the lead's tree");
        let sidecar = copy.with_extension("json");
        fs::write(&sidecar, format!(r#"{{"map":{{}},"kind":{{"Git":{{"base":"{base}"}}}},"name":"Worker"}}"#)).unwrap();
        assert_eq!(kept(&sidecar).unwrap(), Kept::Worktree { base: base.clone() });

        // The worker edits with its tools and through the shell, and builds.
        fs::write(copy.join("a.rs"), "one\ntwo\nthree\n").unwrap();
        fs::remove_file(copy.join("gone.rs")).unwrap();
        fs::create_dir_all(copy.join("src")).unwrap();
        fs::write(copy.join("src/new.rs"), "new\n").unwrap();
        fs::create_dir_all(copy.join(WORKER_TARGET_DIR)).unwrap();
        fs::write(copy.join(WORKER_TARGET_DIR).join("build.o"), "object\n").unwrap();

        let worker: Arc<str> = "Worker".into();
        let copy_root: Arc<Path> = Arc::from(copy.as_path());
        let loaded = load(&worker, &main, &copy_root, &sidecar, &[]).unwrap();
        assert_eq!(loaded.title, "Worker's change");
        assert_eq!(loaded.against, format!("your tree when it started ({})", short(&base)));
        let file = |path: &str, status, old: Option<&str>, new: Option<&str>| {
            (path.to_string(), status, old.map(str::to_owned), new.map(str::to_owned))
        };
        // The lead's own uncommitted file is part of the base, not of the
        // worker's change; the build folder is not part of anything.
        assert_eq!(
            shown(&loaded),
            vec![
                file("a.rs", FileStatus::Modified, Some("one\ntwo\n"), Some("one\ntwo\nthree\n")),
                file("gone.rs", FileStatus::Deleted, Some("bye\n"), None),
                file("src/new.rs", FileStatus::Added, None, Some("new\n")),
            ]
        );
        assert!(loaded.drafts.iter().all(|draft| draft.agents == [worker.clone()]));
        assert_eq!(loaded.drafts[0].disk, Some(copy.join("a.rs")));
        assert_eq!(loaded.drafts[2].new_path, Some(copy.join("src/new.rs")));

        // Undoing one file puts it back as the base has it.
        dove_git::restore(&copy_root, &base, &["gone.rs".into(), "src/new.rs".into()]).unwrap();
        let loaded = load(&worker, &main, &copy_root, &sidecar, &[]).unwrap();
        assert_eq!(shown(&loaded).len(), 1);

        dove_git::worktree::remove(&main, &copy);
        let _ = fs::remove_file(&sidecar);
        let _ = fs::remove_dir_all(&main);
    }

    #[test]
    fn a_held_folder_copy_compares_its_files_with_the_leads() {
        let dir = std::env::temp_dir().join(format!("dove-changes-held-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (main, copy) = (dir.join("main"), dir.join("copy"));
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&copy).unwrap();
        fs::write(main.join("a.txt"), "one\n").unwrap();
        fs::write(copy.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(main.join("gone.txt"), "bye\n").unwrap();
        fs::write(copy.join("new.txt"), "new\n").unwrap();
        let sidecar = dir.join("copy.json");
        fs::write(&sidecar, r#"{"kind":{"Copy":{"base":{"a.txt":1,"gone.txt":2}}},"name":"Worker"}"#).unwrap();
        assert_eq!(kept(&sidecar).unwrap(), Kept::Folder);

        let files: Vec<String> = ["a.txt", "gone.txt", "new.txt", "neither.txt"].map(String::from).to_vec();
        let loaded = load(&"Worker".into(), &main, &Arc::from(copy.as_path()), &sidecar, &files).unwrap();
        assert_eq!(loaded.against, "your tree as it is now");
        let summary: Vec<(String, FileStatus, Option<String>, Option<String>)> = shown(&loaded);
        assert_eq!(
            summary,
            vec![
                ("a.txt".to_string(), FileStatus::Modified, Some("one\n".to_string()), Some("one\ntwo\n".to_string())),
                ("gone.txt".to_string(), FileStatus::Deleted, Some("bye\n".to_string()), None),
                ("new.txt".to_string(), FileStatus::Added, None, Some("new\n".to_string())),
            ]
        );
        assert_eq!(loaded.drafts[1].disk, Some(copy.join("gone.txt")));

        fs::write(&sidecar, r#"{"name":"Worker"}"#).unwrap();
        assert!(kept(&sidecar).is_err());
        assert!(kept(&dir.join("missing.json")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
