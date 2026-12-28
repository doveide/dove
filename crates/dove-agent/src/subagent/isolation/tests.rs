//! Isolation against real git repositories and plain directories in temp
//! folders.

use core::prelude::v1::test;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::json;

use super::*;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A scratch folder with `project/` and `worktrees/`, removed on drop.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("dove-isolation-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("project")).unwrap();
        Self { dir: canonical_key(&dir) }
    }

    fn project(&self) -> PathBuf {
        self.dir.join("project")
    }

    fn worktrees(&self) -> PathBuf {
        self.dir.join("worktrees").join("session-1")
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.project().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.project().join(rel)).unwrap()
    }

    /// A repository with `a.txt`, `b.txt` and `c.txt` committed. The commit's
    /// automatic maintenance runs before it returns, as on Windows: on macOS
    /// and Linux git detaches it by default, and it would still be running
    /// (and pruning worktree entries it finds half-made) while a test goes on.
    fn repo() -> Self {
        let scratch = Self::new();
        let project = scratch.project();
        run_git(&project, &["init", "-q"]);
        let settings = [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("core.autocrlf", "false"),
            ("maintenance.autoDetach", "false"),
            ("gc.autoDetach", "false"),
        ];
        for (key, value) in settings {
            run_git(&project, &["config", key, value]);
        }
        scratch.write("a.txt", "one\ntwo\nthree\nfour\nfive\nsix\nseven\n");
        scratch.write("b.txt", "bee\n");
        scratch.write("c.txt", "sea\n");
        run_git(&project, &["add", "-A"]);
        run_git(&project, &["commit", "-q", "-m", "init"]);
        scratch
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    git(dir, args).unwrap_or_else(|error| panic!("{error}"))
}

fn edit(isolation: &Isolation, rel: &str, text: &str) {
    let path = isolation.map.copy.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn isolated_workers_on_different_files_both_merge_clean_and_clean_up() {
    let s = Scratch::repo();
    // The lead's uncommitted work travels with the workers.
    s.write("c.txt", "sea, edited by the lead\n");
    s.write("notes.md", "untracked\n");
    let first = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    let second = Isolation::create(&s.project(), &s.worktrees(), "Worker2").unwrap();
    assert_eq!(first.cwd(), s.worktrees().join("Worker1"));
    assert_eq!(fs::read_to_string(first.cwd().join("c.txt")).unwrap(), "sea, edited by the lead\n");
    assert_eq!(fs::read_to_string(second.cwd().join("notes.md")).unwrap(), "untracked\n");
    assert_eq!(first.env()[0].1, s.worktrees().join("Worker1").join(TARGET_DIR).to_string_lossy());

    edit(&first, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n");
    edit(&first, ".flock-target/debug/junk", "build output");
    edit(&second, "b.txt", "BEE\n");
    edit(&second, "src/new.rs", "fn main() {}\n");

    let merged = first.finish(MergeMode::Patch, true);
    assert_eq!(merged, Merged::Clean { root: s.project(), files: vec!["a.txt".into()] });
    let merged = second.finish(MergeMode::Patch, true);
    assert_eq!(merged, Merged::Clean { root: s.project(), files: vec!["b.txt".into(), "src/new.rs".into()] });

    assert!(s.read("a.txt").starts_with("ONE\n"));
    assert_eq!(s.read("b.txt"), "BEE\n");
    assert_eq!(s.read("src/new.rs"), "fn main() {}\n");
    assert_eq!(s.read("c.txt"), "sea, edited by the lead\n", "the lead's own change stays");
    assert!(!s.project().join(".flock-target").exists(), "the build directory never merges");
    // Cleanup: the worktrees and their registrations are gone, no patches.
    assert!(!s.worktrees().join("Worker1").exists() && !s.worktrees().join("Worker2").exists());
    assert!(!s.worktrees().join("Worker1.patch").exists());
    assert_eq!(run_git(&s.project(), &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1);
    // Nothing was staged in the lead's index.
    assert_eq!(run_git(&s.project(), &["diff", "--cached", "--name-only"]), "");
}

#[test]
fn the_leads_toolchain_goes_with_a_worker_whose_copy_would_run_another() {
    let s = Scratch::repo();
    s.write("sub/a.txt", "alpha\n");
    let lead = s.project().join("sub");
    let worker = Isolation::create(&lead, &s.worktrees(), "Worker1").unwrap();
    let toolchain = |env: Vec<(String, String)>| env.into_iter().find(|(name, _)| name == "RUSTUP_TOOLCHAIN").map(|(_, value)| value);
    // `rustup override set` for the lead's directory: the copy lies outside it.
    let overridden =
        |dir: &Path| Some(if dir == lead { "1.80-x86_64-pc-windows-msvc" } else { "stable-x86_64-pc-windows-msvc" }.to_owned());
    assert_eq!(toolchain(worker.env_with(overridden)).as_deref(), Some("1.80-x86_64-pc-windows-msvc"));
    // The copy runs the lead's by itself (a `rust-toolchain` file inside the
    // tree, the default), or there is no rustup: nothing is pinned.
    assert_eq!(toolchain(worker.env_with(|_| Some("stable-x86_64-pc-windows-msvc".to_owned()))), None);
    assert_eq!(toolchain(worker.env_with(|_| None)), None);
    // rustup's answer is the name, then why.
    assert_eq!(
        toolchain_name("1.80-x86_64-pc-windows-msvc (directory override for 'C:\\code\\dove')\n"),
        Some("1.80-x86_64-pc-windows-msvc")
    );
    assert_eq!(toolchain_name("/opt/my rust/stage1 (overridden by '/code/rust-toolchain.toml')\n"), Some("/opt/my rust/stage1"));
    assert_eq!(toolchain_name(""), None);
}

#[test]
fn workers_started_together_each_get_their_copy() {
    let s = Scratch::repo();
    s.write("c.txt", "sea, edited by the lead\n");
    // A batch starts its agents at the same moment, in a repository that
    // has never had a worktree.
    let created: Vec<Result<Isolation, String>> = std::thread::scope(|scope| {
        let starting: Vec<_> = (0..16)
            .map(|n| {
                let s = &s;
                scope.spawn(move || Isolation::create(&s.project(), &s.worktrees(), &format!("Worker{n}")))
            })
            .collect();
        starting.into_iter().map(|worker| worker.join().unwrap()).collect()
    });
    for (n, isolation) in created.into_iter().enumerate() {
        let isolation = isolation.unwrap_or_else(|error| panic!("Worker{n}: {error}"));
        assert_eq!(fs::read_to_string(isolation.cwd().join("c.txt")).unwrap(), "sea, edited by the lead\n");
        assert_eq!(fs::read_to_string(isolation.cwd().join("b.txt")).unwrap(), "bee\n");
        assert_eq!(isolation.finish(MergeMode::Patch, true), Merged::Nothing);
    }
}

/// `git worktree add` makes its entry in `.git/worktrees`, then locks it.
/// A worker started in that instant commits the lead's tree in its copy,
/// and git's automatic maintenance after a commit prunes an unlocked entry
/// with nothing in it yet: the add then failed ("could not open
/// '.git/worktrees/Worker4/locked' for writing", workers started together
/// on a slow machine). Here the entry stays half-made the whole time.
#[test]
fn a_worker_starting_leaves_a_worktree_being_added_alone() {
    let s = Scratch::repo();
    let being_added = s.project().join(".git").join("worktrees").join("Worker2");
    fs::create_dir_all(&being_added).unwrap();
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    assert!(being_added.is_dir(), "the entry of the worktree being added was pruned");
    fs::remove_dir(&being_added).unwrap();
    assert_eq!(worker.finish(MergeMode::Patch, true), Merged::Nothing);
}

#[test]
fn making_a_copy_leaves_a_siblings_half_made_worktree_alone() {
    let s = Scratch::repo();
    // Auto maintenance runs inside the command that starts it, not after it.
    run_git(&s.project(), &["config", "maintenance.autoDetach", "false"]);
    // `git worktree add` makes its entry, then writes `locked` into it: in
    // between, a prune deletes it, and the sibling's `add` fails.
    let half_made = s.project().join(".git").join("worktrees").join("Worker2");
    fs::create_dir_all(&half_made).unwrap();
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    assert!(half_made.is_dir(), "the sibling's entry was pruned");
    assert_eq!(worker.finish(MergeMode::Patch, true), Merged::Nothing);
}

#[test]
fn the_same_lines_conflict_and_the_patch_is_saved() {
    let s = Scratch::repo();
    let first = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    let second = Isolation::create(&s.project(), &s.worktrees(), "Worker2").unwrap();
    let third = Isolation::create(&s.project(), &s.worktrees(), "Worker3").unwrap();
    edit(&first, "a.txt", "one\nTWO (first)\nthree\nfour\nfive\nsix\nseven\n");
    edit(&second, "a.txt", "one\nTWO (second)\nthree\nfour\nfive\nsix\nseven\n");
    edit(&third, "a.txt", "one\nTWO (third)\nthree\nfour\nfive\nsix\nseven\n");

    assert!(matches!(first.finish(MergeMode::Patch, true), Merged::Clean { .. }));
    let after_first = s.read("a.txt");

    let merged = second.finish(MergeMode::Patch, true);
    let Merged::Conflict { files, patch, copy, markers: false, .. } = &merged else { panic!("{merged:?}") };
    assert_eq!(files, &["a.txt"]);
    assert_eq!(patch, &s.worktrees().join("Worker2.patch"));
    assert!(fs::read_to_string(patch).unwrap().contains("+TWO (second)"));
    assert!(copy.join("a.txt").is_file(), "the conflicting worktree is kept");
    assert_eq!(s.read("a.txt"), after_first, "the lead's tree is untouched");
    let report = merged.report();
    assert!(report.contains("a.txt") && report.contains("Worker2.patch"), "{report}");

    // Asked for markers: they land in the file.
    let merged = third.finish(MergeMode::Markers, true);
    assert!(matches!(&merged, Merged::Conflict { markers: true, .. }), "{merged:?}");
    let text = s.read("a.txt");
    assert!(text.contains("<<<<<<< lead\nTWO (first)\n") && text.contains("TWO (third)\n>>>>>>> Worker3"), "{text}");
}

#[test]
fn a_tree_that_moved_merges_three_way() {
    let s = Scratch::repo();
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    edit(&worker, "a.txt", "one\ntwo\nthree\nfour\nfive\nsix\nSEVEN\n");
    // The lead edits inside the patch's context, so it no longer applies.
    s.write("a.txt", "one\ntwo\nthree\nfour\nFIVE\nsix\nseven\n");
    let merged = worker.finish(MergeMode::Patch, true);
    assert!(matches!(merged, Merged::Clean { .. }), "{merged:?}");
    assert_eq!(s.read("a.txt"), "one\ntwo\nthree\nfour\nFIVE\nsix\nSEVEN\n");
}

#[test]
fn a_worker_that_failed_is_saved_not_merged() {
    let s = Scratch::repo();
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    edit(&worker, "b.txt", "half done\n");
    let merged = worker.finish(MergeMode::Patch, false);
    assert_eq!(merged, Merged::Unmerged { patch: Some(s.worktrees().join("Worker1.patch")) });
    assert_eq!(s.read("b.txt"), "bee\n");
    assert!(!s.worktrees().join("Worker1").exists());
}

#[test]
fn a_patch_of_thousands_of_lines_is_saved_whole() {
    let s = Scratch::repo();
    let big: String = (0..3000).map(|n| format!("line {n}\n")).collect();
    // A worker that crashed: its patch is all that is left of its change.
    let crashed = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    edit(&crashed, "big.txt", &big);
    edit(&crashed, "z.txt", "last file\n");
    let merged = crashed.finish(MergeMode::Patch, false);
    let patch_path = s.worktrees().join("Worker1.patch");
    assert_eq!(merged, Merged::Unmerged { patch: Some(patch_path.clone()) });
    assert!(!s.worktrees().join("Worker1").exists());
    let patch = fs::read_to_string(&patch_path).unwrap();
    assert!(patch.lines().count() > 3000, "{} lines", patch.lines().count());
    assert!(patch.contains("+line 2999\n") && patch.ends_with("+last file\n"));
    run_git(&s.project(), &["apply", "--check", &patch_path.to_string_lossy()]);
    run_git(&s.project(), &["apply", &patch_path.to_string_lossy()]);
    assert_eq!(s.read("big.txt"), big);
    assert_eq!(s.read("z.txt"), "last file\n");

    // A finished one merges through its patch, all of it.
    let finished = Isolation::create(&s.project(), &s.worktrees(), "Worker2").unwrap();
    let rewritten: String = (0..3000).map(|n| format!("LINE {n}\n")).collect();
    edit(&finished, "big.txt", &rewritten);
    assert_eq!(finished.finish(MergeMode::Patch, true), Merged::Clean { root: s.project(), files: vec!["big.txt".into()] });
    assert_eq!(s.read("big.txt"), rewritten);
}

#[test]
fn a_patch_short_of_the_change_is_never_saved_as_it() {
    let s = Scratch::repo();
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    edit(&worker, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n");
    edit(&worker, "b.txt", "BEE\n");
    let (_, patch) = worker.changes().unwrap();
    worker.save_patch(&patch).unwrap();
    // Cut after the first file: still a patch git applies, but not the change.
    let text = String::from_utf8(patch).unwrap();
    let cut = text.find("diff --git a/b.txt").unwrap();
    let error = worker.save_patch(&text.as_bytes()[..cut]).unwrap_err();
    assert!(error.contains("Worker1.patch is not the whole change"), "{error}");
    assert!(!s.worktrees().join("Worker1.index").exists(), "the scratch index is gone");
    // Cut inside a hunk: git refuses it.
    let error = worker.save_patch(&text.as_bytes()[..text.len() - 4]).unwrap_err();
    assert!(error.contains("not the whole change"), "{error}");
}

#[test]
fn without_git_a_copy_is_diffed_by_hashes() {
    let s = Scratch::new();
    s.write(".gitignore", "build/\n");
    s.write("a.txt", "alpha\n");
    s.write("sub/b.txt", "beta\n");
    s.write("build/out.bin", "big");
    let first = Isolation::create(&s.project().join("sub"), &s.worktrees(), "Worker1").unwrap();
    let second = Isolation::create(&s.project(), &s.worktrees(), "Worker2").unwrap();
    // The worker's cwd keeps its place inside the copied tree.
    assert_eq!(first.cwd(), s.worktrees().join("Worker1"));
    assert!(!s.worktrees().join("Worker2").join("build").exists(), ".gitignore'd files aren't copied");

    edit(&second, "a.txt", "ALPHA\n");
    edit(&second, "c.txt", "new\n");
    fs::remove_file(second.map.copy.join("sub/b.txt")).unwrap();
    let merged = second.finish(MergeMode::Patch, true);
    assert_eq!(merged, Merged::Clean { root: s.project(), files: vec!["a.txt".into(), "c.txt".into(), "sub/b.txt".into()] });
    assert_eq!(s.read("a.txt"), "ALPHA\n");
    assert_eq!(s.read("c.txt"), "new\n");
    assert!(!s.project().join("sub/b.txt").exists());
    assert!(!s.worktrees().join("Worker2").exists());

    // Both sides changed it: a conflict, the tree untouched, the patch saved.
    let third = Isolation::create(&s.project(), &s.worktrees(), "Worker3").unwrap();
    edit(&third, "a.txt", "from the worker\n");
    s.write("a.txt", "from the lead\n");
    let merged = third.finish(MergeMode::Patch, true);
    let Merged::Conflict { files, patch, .. } = &merged else { panic!("{merged:?}") };
    assert_eq!(files, &["a.txt"]);
    assert_eq!(s.read("a.txt"), "from the lead\n");
    let patch = fs::read_to_string(patch).unwrap();
    assert!(patch.contains("--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-from the lead\n+from the worker\n"), "{patch}");
    drop(first);
}

#[test]
fn paths_map_between_the_copy_and_the_tree() {
    let map = PathMap { main: PathBuf::from("C:/code/dove"), given: None, copy: PathBuf::from("C:/agent/worktrees/s/W1") };
    assert_eq!(map.to_main(Path::new("C:/agent/worktrees/s/W1/src/a.rs")), PathBuf::from("C:/code/dove/src/a.rs"));
    assert_eq!(map.to_main(Path::new("D:/other/a.rs")), PathBuf::from("D:/other/a.rs"));
    let args = map.args_to_copy(json!({
        "path": "C:/code/dove/src/a.rs",
        "command": "cargo test --manifest-path C:\\code\\dove\\Cargo.toml",
        "list": ["C:/code/doves/x"],
    }));
    assert_eq!(args["path"], "C:/agent/worktrees/s/W1/src/a.rs");
    assert_eq!(args["command"], "cargo test --manifest-path C:\\agent\\worktrees\\s\\W1\\Cargo.toml");
    assert_eq!(args["list"][0], "C:/code/doves/x", "only whole path segments");

    // The session's own spelling of the tree (a short name, a symlink) goes
    // to the copy too, the longer spelling first.
    let short = PathMap {
        main: PathBuf::from("C:/Users/runneradmin/dove"),
        given: Some(PathBuf::from("C:/Users/RUNNER~1/dove")),
        copy: PathBuf::from("C:/agent/worktrees/s/W1"),
    };
    assert_eq!(
        short.args_to_copy(json!("C:\\Users\\RUNNER~1\\dove\\a.rs and C:/Users/runneradmin/dove/b.rs")),
        json!("C:\\agent\\worktrees\\s\\W1\\a.rs and C:/agent/worktrees/s/W1/b.rs")
    );
    let nested =
        PathMap { main: PathBuf::from("/private/var/t/dove"), given: Some(PathBuf::from("/var/t/dove")), copy: PathBuf::from("/a/W1") };
    assert_eq!(nested.args_to_copy(json!("/private/var/t/dove/x /var/t/dove/y")), json!("/a/W1/x /a/W1/y"));
}

#[test]
fn a_review_holds_the_change_until_the_user_merges_or_discards_it() {
    let s = Scratch::repo();
    let agent_dir = s.dir.join("agent");
    let worktrees = agent_dir.join("worktrees").join("session-1");
    let first = Isolation::create(&s.project(), &worktrees, "Worker1").unwrap();
    let second = Isolation::create(&s.project(), &worktrees, "Worker2").unwrap();
    let third = Isolation::create(&s.project(), &worktrees, "Worker3").unwrap();
    edit(&first, "a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n");
    edit(&second, "b.txt", "BEE\n");
    edit(&third, "a.txt", "one (third)\ntwo\nthree\nfour\nfive\nsix\nseven\n");

    let merged = first.finish(MergeMode::Review, true);
    assert!(matches!(&merged, Merged::Held { files, .. } if files == &["a.txt"]), "{merged:?}");
    assert!(merged.report().contains("wait for the user's review"), "{}", merged.report());
    assert!(matches!(second.finish(MergeMode::Review, true), Merged::Held { .. }));
    assert!(matches!(third.finish(MergeMode::Review, true), Merged::Held { .. }));
    assert_eq!(s.read("a.txt"), "one\ntwo\nthree\nfour\nfive\nsix\nseven\n", "nothing merged on its own");

    let held = held_merges(&agent_dir, "session-1");
    let workers: Vec<&str> = held.iter().map(|held| held.worker.as_str()).collect();
    assert_eq!(workers, ["Worker1", "Worker2", "Worker3"]);
    assert_eq!((held[0].files.as_slice(), held[0].added, held[0].removed, held[0].clean), (&["a.txt".to_owned()][..], 1, 1, true));
    assert_eq!(held[0].root, s.project());
    assert!(held[0].patch.is_file() && held[0].copy.is_dir());

    // The user merges the first: the tree changes, its copy goes.
    assert_eq!(merge_held(&agent_dir, "session-1", "Worker1").unwrap(), ["a.txt"]);
    assert!(s.read("a.txt").starts_with("ONE\n"));
    assert!(!worktrees.join("Worker1").exists() && !worktrees.join("Worker1.patch").exists() && !worktrees.join("Worker1.json").exists());
    // The third now conflicts with what merged: listed as not clean, and
    // merging it leaves everything as it is.
    let held = held_merges(&agent_dir, "session-1");
    let third = held.iter().find(|held| held.worker == "Worker3").unwrap();
    assert!(!third.clean);
    let error = merge_held(&agent_dir, "session-1", "Worker3").unwrap_err();
    assert!(error.contains("a.txt"), "{error}");
    assert!(s.read("a.txt").starts_with("ONE\n") && worktrees.join("Worker3").is_dir());
    // Discarded: gone, the tree untouched.
    discard_held(&agent_dir, "session-1", "Worker2").unwrap();
    discard_held(&agent_dir, "session-1", "Worker3").unwrap();
    assert_eq!(s.read("b.txt"), "bee\n");
    assert!(held_merges(&agent_dir, "session-1").is_empty());
    assert!(discard_held(&agent_dir, "session-1", "Worker2").is_err());
    assert_eq!(run_git(&s.project(), &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1);
}

#[test]
fn a_conflict_kept_in_patch_mode_is_listed_too() {
    let s = Scratch::repo();
    let agent_dir = s.dir.join("agent");
    let worktrees = agent_dir.join("worktrees").join("session-2");
    let worker = Isolation::create(&s.project(), &worktrees, "Worker1").unwrap();
    edit(&worker, "c.txt", "worker's sea\n");
    s.write("c.txt", "lead's sea\n");
    assert!(matches!(worker.finish(MergeMode::Patch, true), Merged::Conflict { .. }));
    let held = held_merges(&agent_dir, "session-2");
    assert_eq!((held.len(), held[0].clean), (1, false));
    // Once the lead's edit is gone it merges.
    s.write("c.txt", "sea\n");
    assert_eq!(merge_held(&agent_dir, "session-2", "Worker1").unwrap(), ["c.txt"]);
    assert_eq!(s.read("c.txt"), "worker's sea\n");
}

#[test]
fn a_held_copy_outside_git_merges_later() {
    let s = Scratch::new();
    s.write("a.txt", "alpha\n");
    let agent_dir = s.dir.join("agent");
    let worker = Isolation::create(&s.project(), &agent_dir.join("worktrees").join("s"), "Worker1").unwrap();
    edit(&worker, "a.txt", "ALPHA\n");
    assert!(matches!(worker.finish(MergeMode::Review, true), Merged::Held { .. }));
    let held = held_merges(&agent_dir, "s");
    assert_eq!((held[0].files.as_slice(), held[0].clean), (&["a.txt".to_owned()][..], true));
    assert_eq!(merge_held(&agent_dir, "s", "Worker1").unwrap(), ["a.txt"]);
    assert_eq!(s.read("a.txt"), "ALPHA\n");
}

#[test]
fn merge_modes_parse() {
    assert_eq!(MergeMode::parse("review"), Some(MergeMode::Review));
    assert_eq!(MergeMode::parse(" markers "), Some(MergeMode::Markers));
    assert_eq!(MergeMode::parse("squash"), None);
}

#[test]
fn the_default_merge_lives_in_config_json() {
    let s = Scratch::new();
    let agent_dir = s.dir.join("agent");
    assert_eq!(default_merge(&agent_dir), MergeMode::Patch);
    fs::create_dir_all(&agent_dir).unwrap();
    fs::write(agent_dir.join("config.json"), r#"{"thinking": "low"}"#).unwrap();
    set_default_merge(&agent_dir, MergeMode::Review).unwrap();
    assert_eq!(default_merge(&agent_dir), MergeMode::Review);
    assert!(agent_dir.join("config.json.bak").exists(), "legacy config.json backed up");
    let (resolved, _) = dove_config::agent::load_resolved_agent_values(&agent_dir);
    assert_eq!(resolved[dove_config::agent::keys::EFFORT], json!("low"));
    assert_eq!(resolved[dove_config::agent::keys::ISOLATION_MERGE], json!("review"));
}

/// dove closed or crashed under a worker: nothing finished its copy. Brought
/// back, it goes on in that copy, with the edits it had made.
#[test]
fn a_worker_cut_off_goes_on_in_the_copy_it_left() {
    let plain = Scratch::new();
    plain.write("a.txt", "one\n");
    for scratch in [Scratch::repo(), plain] {
        let first = Isolation::create(&scratch.project(), &scratch.worktrees(), "w1").unwrap();
        edit(&first, "new.txt", "half done\n");
        let copy = first.map.copy.clone();
        drop(first);

        let again = Isolation::reopen(&scratch.project(), &scratch.worktrees(), "w1").unwrap();
        assert_eq!(again.map.copy, copy, "the same copy");
        assert_eq!(fs::read_to_string(copy.join("new.txt")).unwrap(), "half done\n", "its edits are as it left them");
        assert!(!scratch.project().join("new.txt").exists(), "and none of the lead's tree yet");
        edit(&again, "more.txt", "the rest\n");
        let merged = again.finish(MergeMode::Patch, true);
        assert!(matches!(merged, Merged::Clean { .. }), "{merged:?}");
        assert_eq!((scratch.read("new.txt"), scratch.read("more.txt")), ("half done\n".to_owned(), "the rest\n".to_owned()));
        let left: Vec<_> = fs::read_dir(scratch.worktrees()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// A worker that failed or was stopped left its change as a patch. Revived,
/// a new copy gets the change back; where the tree moved under it, the
/// worker doesn't go on and the patch stays.
#[test]
fn a_saved_change_is_put_back_in_a_new_copy_or_stays_a_patch() {
    let scratch = Scratch::repo();
    let first = Isolation::create(&scratch.project(), &scratch.worktrees(), "w1").unwrap();
    edit(&first, "a.txt", "one\nTWO\nthree\nfour\nfive\nsix\nseven\n");
    edit(&first, "new.txt", "added\n");
    let copy = first.map.copy.clone();
    let Merged::Unmerged { patch: Some(patch) } = first.finish(MergeMode::Patch, false) else { panic!("its change is saved") };
    assert!(!copy.exists(), "a worker that failed keeps no copy");

    let again = Isolation::reopen(&scratch.project(), &scratch.worktrees(), "w1").unwrap();
    assert_eq!(fs::read_to_string(copy.join("a.txt")).unwrap(), "one\nTWO\nthree\nfour\nfive\nsix\nseven\n");
    assert_eq!(fs::read_to_string(copy.join("new.txt")).unwrap(), "added\n");
    assert_eq!(scratch.read("a.txt"), "one\ntwo\nthree\nfour\nfive\nsix\nseven\n", "the lead's tree is untouched");
    assert!(matches!(again.finish(MergeMode::Patch, false), Merged::Unmerged { patch: Some(_) }));

    // The lead rewrote the same file meanwhile.
    scratch.write("a.txt", "something else\n");
    let error = Isolation::reopen(&scratch.project(), &scratch.worktrees(), "w1").map(|_| ()).unwrap_err();
    assert!(error.contains(&patch.display().to_string()), "it says where the change is: {error}");
    assert!(patch.exists() && !copy.exists(), "the patch stays, no half-made copy does");
    assert_eq!(scratch.read("a.txt"), "something else\n");
}

/// A copy nothing describes (left by a dove that kept no record) is the
/// only place its edits are: never taken over, never cleared.
#[test]
fn a_copy_without_its_record_is_left_alone() {
    let scratch = Scratch::repo();
    let first = Isolation::create(&scratch.project(), &scratch.worktrees(), "w1").unwrap();
    edit(&first, "new.txt", "only here\n");
    fs::remove_file(scratch.worktrees().join("w1.live")).unwrap();

    let error = Isolation::reopen(&scratch.project(), &scratch.worktrees(), "w1").map(|_| ()).unwrap_err();
    assert!(error.contains("no record") && error.contains(&first.map.copy.display().to_string()), "{error}");
    assert_eq!(fs::read_to_string(first.map.copy.join("new.txt")).unwrap(), "only here\n");
    first.remove();
}

/// A worker stopped before it touched a tracked file: all it made is new
/// files, one in a folder of its own. They are its change, saved whole,
/// listed for the user and applied where the lead works.
#[test]
fn a_stopped_worker_with_only_new_files_saves_them_and_they_apply() {
    let s = Scratch::repo();
    let agent_dir = s.dir.clone();
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    edit(&worker, "src/tt.rs", "pub struct Tt;\n");
    edit(&worker, "tests/transposition.rs", "#[test]\nfn probe() {}\n");
    let patch = s.worktrees().join("Worker1.patch");
    assert_eq!(worker.finish(MergeMode::Patch, false), Merged::Unmerged { patch: Some(patch.clone()) });
    assert!(!s.worktrees().join("Worker1").exists());

    let saved = saved_changes(&agent_dir, "session-1");
    assert_eq!(
        saved,
        vec![SavedChange {
            worker: "Worker1".into(),
            patch: patch.clone(),
            files: vec!["src/tt.rs".into(), "tests/transposition.rs".into()]
        }]
    );
    // From a folder inside the project, the patch applies at its root.
    fs::create_dir_all(s.project().join("src")).unwrap();
    let files = apply_saved(&agent_dir, "session-1", "Worker1", &s.project().join("src")).unwrap();
    assert_eq!(files, ["src/tt.rs", "tests/transposition.rs"]);
    assert_eq!(s.read("src/tt.rs"), "pub struct Tt;\n");
    assert_eq!(s.read("tests/transposition.rs"), "#[test]\nfn probe() {}\n");
    assert!(!patch.exists() && saved_changes(&agent_dir, "session-1").is_empty(), "applied, it is gone");
}

/// Outside git a stopped worker's new file is in its patch too.
#[test]
fn a_stopped_worker_outside_git_saves_its_new_files() {
    let s = Scratch::new();
    s.write("a.txt", "one\n");
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    edit(&worker, "src/new.rs", "fn main() {}\n");
    let patch = s.worktrees().join("Worker1.patch");
    assert_eq!(worker.finish(MergeMode::Patch, false), Merged::Unmerged { patch: Some(patch.clone()) });
    let text = fs::read_to_string(&patch).unwrap();
    assert!(text.contains("+fn main() {}"), "{text}");
    assert_eq!(saved_changes(&s.dir, "session-1")[0].files, ["src/new.rs"]);
    let error = apply_saved(&s.dir, "session-1", "Worker1", &s.project()).unwrap_err();
    assert!(error.contains("not in a git repository") && error.contains(&patch.display().to_string()), "{error}");
    assert!(patch.exists(), "a patch that can't be applied stays");
}

/// A team stopped at once: its workers' copies are put away together, and
/// each one's change is saved; one that changed nothing has no patch.
#[test]
fn workers_stopped_together_each_save_their_change() {
    let s = Scratch::repo();
    let workers: Vec<Isolation> = (0..4).map(|n| Isolation::create(&s.project(), &s.worktrees(), &format!("Worker{n}")).unwrap()).collect();
    for (n, worker) in workers.iter().enumerate().skip(1) {
        edit(worker, &format!("new{n}.txt"), "made\n");
    }
    edit(&workers[1], "a.txt", "changed\n");
    let ends: Vec<Merged> = std::thread::scope(|scope| {
        let ending: Vec<_> = workers.into_iter().map(|worker| scope.spawn(move || worker.finish(MergeMode::Patch, false))).collect();
        ending.into_iter().map(|end| end.join().unwrap()).collect()
    });
    assert_eq!(ends[0], Merged::Unmerged { patch: None });
    for (n, end) in ends.iter().enumerate().skip(1) {
        let patch = s.worktrees().join(format!("Worker{n}.patch"));
        assert_eq!(end, &Merged::Unmerged { patch: Some(patch.clone()) });
        run_git(&s.project(), &["apply", "--check", &patch.to_string_lossy()]);
    }
    let saved: Vec<String> = saved_changes(&s.dir, "session-1").into_iter().map(|saved| saved.worker).collect();
    assert_eq!(saved, ["Worker1", "Worker2", "Worker3"]);
}

/// Another agent storing the same object at that moment is no failure; any
/// other error is, at once.
#[test]
fn git_runs_again_after_losing_the_race_for_an_object() {
    let race = "git add -A -- . failed: error: unable to write file C:/p/.git/objects/c5/f1b8: Permission denied\nerror: a.txt: failed to insert into database";
    let mut left = 2;
    let run = || {
        if left == 0 {
            return Ok(b"done".to_vec());
        }
        left -= 1;
        Err(race.to_owned())
    };
    assert_eq!(again_after_object_race(run), Ok(b"done".to_vec()));

    for (error, expected) in
        [(race, OBJECT_TRIES), ("git apply failed: error: unable to write file 'a.txt' mode 100644: Permission denied", 1)]
    {
        let mut runs = 0;
        let run = || {
            runs += 1;
            Err(error.to_owned())
        };
        assert_eq!(again_after_object_race(run), Err(error.to_owned()));
        assert_eq!(runs, expected, "{error}");
    }
}

/// Regression test for repos whose `.gitignore` lists `.flock-target` and `target`:
/// staging must NOT fail with git's `The following paths are ignored by one of your .gitignore files`.
#[test]
fn worktree_merges_cleanly_when_gitignore_ignores_target_and_flock_target() {
    let s = Scratch::repo();
    fs::write(s.project().join(".gitignore"), "/target\n/.flock-target\n").unwrap();
    run_git(&s.project(), &["add", ".gitignore"]);
    run_git(&s.project(), &["commit", "-q", "-m", "ignore target"]);

    let worker = Isolation::create(&s.project(), &s.worktrees(), "Builder1").unwrap();
    // Simulate cargo building inside `.flock-target` AND editing a real source file.
    fs::create_dir_all(worker.cwd().join(TARGET_DIR).join("debug")).unwrap();
    fs::write(worker.cwd().join(TARGET_DIR).join("debug/artifact"), "bin").unwrap();
    edit(&worker, "src_clean.rs", "pub fn ok() -> bool { true }\n");

    let merged = worker.finish(MergeMode::Patch, true);
    assert!(matches!(&merged, Merged::Clean { files, .. } if files == &["src_clean.rs"]), "{merged:?}");
    assert_eq!(s.read("src_clean.rs"), "pub fn ok() -> bool { true }\n");
}

#[test]
fn isolation_create_and_reopen_refuse_traversal_and_leave_outside_canary_untouched() {
    for s in [Scratch::repo(), Scratch::new()] {
        let canary = s.dir.join("canary_dir");
        fs::create_dir_all(&canary).unwrap();
        let sentinel = canary.join("precious.txt");
        fs::write(&sentinel, "do not delete").unwrap();

        let worktrees = s.worktrees();
        let bad_names = [
            "../../canary_dir",
            "../../../../../canary_dir",
            "../canary_dir",
            "foo/bar",
            r"foo\bar",
            "..",
            ".",
            "C:foo",
            "bad\0name",
            "bad\nname",
            "Worker1.json",
            "-rf",
        ];
        for name in bad_names {
            assert!(Isolation::create(&s.project(), &worktrees, name).is_err(), "create should refuse {name:?}");
            assert!(Isolation::reopen(&s.project(), &worktrees, name).is_err(), "reopen should refuse {name:?}");
            assert!(merge_held(&s.dir, "session-1", name).is_err(), "merge_held should refuse {name:?}");
            assert!(discard_held(&s.dir, "session-1", name).is_err(), "discard_held should refuse {name:?}");
            assert!(apply_saved(&s.dir, "session-1", name, &s.project()).is_err(), "apply_saved should refuse {name:?}");
        }

        // Unsafe session IDs are refused too.
        assert!(merge_held(&s.dir, "../../canary_dir", "Worker1").is_err());
        assert!(discard_held(&s.dir, "../../canary_dir", "Worker1").is_err());
        assert!(apply_saved(&s.dir, "../../canary_dir", "Worker1", &s.project()).is_err());
        assert!(held_merges(&s.dir, "../../canary_dir").is_empty());
        assert!(saved_changes(&s.dir, "../../canary_dir").is_empty());

        // Direct calls to create_worktree / create_copy refuse escaped paths before deleting anything.
        assert!(create_worktree(&s.project(), &worktrees, &worktrees.join("../../canary_dir")).is_err());
        assert!(create_copy(&s.project(), &worktrees, &worktrees.join("../../canary_dir")).is_err());

        // A tampered sidecar pointing at the canary directory must never delete it on discard.
        fs::create_dir_all(&worktrees).unwrap();
        let fake = Isolation {
            map: PathMap { main: s.project(), given: None, copy: canary.clone() },
            cwd: canary.clone(),
            patch_path: worktrees.join("Evil.patch"),
            kind: Kind::Copy { base: BTreeMap::new() },
            name: "Evil".to_owned(),
        };
        fs::write(worktrees.join("Evil.json"), serde_json::to_vec(&fake).unwrap()).unwrap();
        assert!(discard_held(&s.dir, "session-1", "Evil").is_err());
        fake.remove();

        assert!(canary.is_dir(), "canary directory must remain intact");
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "do not delete");
    }
}

#[cfg(unix)]
#[test]
fn isolation_refuses_symlink_pointing_outside_worktrees_dir() {
    use std::os::unix::fs::symlink;

    let s = Scratch::new();
    let canary = s.dir.join("canary_symlink_target");
    fs::create_dir_all(&canary).unwrap();
    fs::write(canary.join("keep.txt"), "safe").unwrap();

    let worktrees = s.worktrees();
    fs::create_dir_all(&worktrees).unwrap();
    symlink(&canary, worktrees.join("LinkedWorker")).unwrap();

    assert!(Isolation::create(&s.project(), &worktrees, "LinkedWorker").is_err());
    assert!(canary.is_dir());
    assert_eq!(fs::read_to_string(canary.join("keep.txt")).unwrap(), "safe");
}

#[test]
fn merge_file_temp_dir_does_not_collide_on_dotted_paths() {
    let dir = Path::new("/tmp/worktrees/session-1");
    assert_eq!(append_extension(&dir.join("v1.0"), "merge"), dir.join("v1.0.merge"));
    assert_eq!(append_extension(&dir.join("v1.1"), "merge"), dir.join("v1.1.merge"));
    assert_ne!(append_extension(&dir.join("v1.0"), "merge"), append_extension(&dir.join("v1.1"), "merge"));
    assert_eq!(append_extension(&dir.join("Worker1"), "merge"), dir.join("Worker1.merge"));
}

#[test]
fn snapshot_for_localization_captures_file_deletions() {
    let s = Scratch::repo();
    let worker = Isolation::create(&s.project(), &s.worktrees(), "Deleter1").unwrap();
    fs::remove_file(worker.cwd().join("a.txt")).unwrap();

    let (base, changes) = worker.snapshot_for_localization().expect("deletion must produce a localization snapshot");
    assert_eq!(base.get("a.txt").map(Vec::as_slice), Some(b"one\ntwo\nthree\nfour\nfive\nsix\nseven\n".as_slice()));
    assert_eq!(changes.get("a.txt"), Some(&None), "deleted file must be recorded as None");

    let merged = worker.finish(MergeMode::Patch, true);
    assert!(matches!(&merged, Merged::Clean { files, .. } if files == &["a.txt"]), "{merged:?}");
    assert!(!s.project().join("a.txt").exists());
}

#[test]
fn ordered_merge_group_merges_strictly_in_canonical_lane_order_regardless_of_completion_order() {
    // Reversed and shuffled delay schedules (ms) for lanes 0, 1, 2.
    let schedules = [[150u64, 60, 0], [120, 0, 60], [0, 120, 60]];
    for delays in schedules {
        let s = Scratch::repo();
        let w0 = Isolation::create(&s.project(), &s.worktrees(), "Worker0").unwrap();
        let w1 = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
        let w2 = Isolation::create(&s.project(), &s.worktrees(), "Worker2").unwrap();

        // All three lanes edit line 2 of `a.txt` with conflicting content;
        // lanes 0 and 2 also create disjoint files.
        edit(&w0, "a.txt", "one\nFROM_LANE_0\nthree\nfour\nfive\nsix\nseven\n");
        edit(&w0, "lane0.txt", "zero\n");
        edit(&w1, "a.txt", "one\nFROM_LANE_1\nthree\nfour\nfive\nsix\nseven\n");
        edit(&w2, "a.txt", "one\nFROM_LANE_2\nthree\nfour\nfive\nsix\nseven\n");
        edit(&w2, "lane2.txt", "two\n");

        let (group, tickets) = OrderedMergeGroup::new(3);
        let order = Arc::new(Mutex::new(Vec::<usize>::new()));
        let mut iter = tickets.into_iter();
        let jobs = [
            (0usize, "Worker0", w0, iter.next().unwrap(), delays[0]),
            (1usize, "Worker1", w1, iter.next().unwrap(), delays[1]),
            (2usize, "Worker2", w2, iter.next().unwrap(), delays[2]),
        ];

        let results: Vec<(usize, Merged, LaneMergeOutcome)> = std::thread::scope(|scope| {
            let handles: Vec<_> = jobs
                .into_iter()
                .map(|(lane, name, iso, ticket, delay_ms)| {
                    let order = order.clone();
                    scope.spawn(move || {
                        if delay_ms > 0 {
                            std::thread::sleep(Duration::from_millis(delay_ms));
                        }
                        let (merged, outcome) = ticket.finish(name, iso, MergeMode::Patch, true);
                        order.lock().unwrap().push(lane);
                        (lane, merged, outcome)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        // Repo state MUST always have lane 0's edits, never lane 1's or lane 2's.
        assert_eq!(s.read("a.txt"), "one\nFROM_LANE_0\nthree\nfour\nfive\nsix\nseven\n", "delays={delays:?}");
        assert_eq!(s.read("lane0.txt"), "zero\n", "delays={delays:?}");
        assert!(!s.project().join("lane2.txt").exists(), "conflicting lane 2 patch must leave tree untouched (delays={delays:?})");

        // Lane 0 always merges cleanly; lanes 1 and 2 deterministically take conflicts.
        assert!(
            matches!(&results[0].1, Merged::Clean { files, .. } if files == &["a.txt", "lane0.txt"]),
            "delays={delays:?}: {:?}",
            results[0]
        );
        assert!(
            matches!(&results[1].1, Merged::Conflict { files, markers: false, .. } if files == &["a.txt"]),
            "delays={delays:?}: {:?}",
            results[1]
        );
        assert!(
            matches!(&results[2].1, Merged::Conflict { files, markers: false, .. } if files == &["a.txt"]),
            "delays={delays:?}: {:?}",
            results[2]
        );

        // Patch files deterministically hold lane 1's and lane 2's changes.
        assert!(fs::read_to_string(s.worktrees().join("Worker1.patch")).unwrap().contains("+FROM_LANE_1"));
        assert!(fs::read_to_string(s.worktrees().join("Worker2.patch")).unwrap().contains("+FROM_LANE_2"));

        // Canonical outcomes vector is always strictly ordered 0 -> 1 -> 2.
        let outcomes = group.outcomes();
        assert_eq!(outcomes.len(), 3, "delays={delays:?}");
        assert_eq!((outcomes[0].lane_index, outcomes[0].worker.as_str()), (0, "Worker0"));
        assert_eq!((outcomes[1].lane_index, outcomes[1].worker.as_str()), (1, "Worker1"));
        assert_eq!((outcomes[2].lane_index, outcomes[2].worker.as_str()), (2, "Worker2"));
        assert!(matches!(outcomes[0].status, LaneMergeStatus::Clean { .. }));
        assert!(matches!(outcomes[1].status, LaneMergeStatus::Conflict { .. }));
        assert!(matches!(outcomes[2].status, LaneMergeStatus::Conflict { .. }));
    }
}

#[test]
fn ordered_merge_group_raii_drop_guard_unblocks_later_lanes_on_panic_or_early_abort() {
    // Part A: Lane 0 panics before reaching merge while lanes 1 and 2 are waiting.
    let s = Scratch::repo();
    let w1 = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    let w2 = Isolation::create(&s.project(), &s.worktrees(), "Worker2").unwrap();
    edit(&w1, "b.txt", "LANE_1_OK\n");
    edit(&w2, "c.txt", "LANE_2_OK\n");

    let (group, tickets) = OrderedMergeGroup::new(3);
    let mut iter = tickets.into_iter();
    let t0 = iter.next().unwrap();
    let t1 = iter.next().unwrap();
    let t2 = iter.next().unwrap();

    let (m1, m2) = std::thread::scope(|scope| {
        let h0 = scope.spawn(move || {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _held = t0;
                std::thread::sleep(Duration::from_millis(40));
                panic!("simulated lane 0 crash before merge");
            }));
            assert!(panicked.is_err());
        });
        let h1 = scope.spawn(move || t1.finish("Worker1", w1, MergeMode::Patch, true));
        let h2 = scope.spawn(move || t2.finish("Worker2", w2, MergeMode::Patch, true));
        h0.join().unwrap();
        (h1.join().unwrap(), h2.join().unwrap())
    });

    assert!(matches!(m1.0, Merged::Clean { .. }), "{:?}", m1.0);
    assert!(matches!(m2.0, Merged::Clean { .. }), "{:?}", m2.0);
    assert_eq!(s.read("b.txt"), "LANE_1_OK\n");
    assert_eq!(s.read("c.txt"), "LANE_2_OK\n");

    let outcomes = group.outcomes();
    assert_eq!(outcomes.len(), 3);
    assert!(matches!(&outcomes[0].status, LaneMergeStatus::Skipped { .. }), "{:?}", outcomes[0]);
    assert!(matches!(&outcomes[1].status, LaneMergeStatus::Clean { .. }), "{:?}", outcomes[1]);
    assert!(matches!(&outcomes[2].status, LaneMergeStatus::Clean { .. }), "{:?}", outcomes[2]);

    // Part B: Lane 1 drops early before lane 0 finishes; once lane 0 merges, lane 2 proceeds immediately.
    let s2 = Scratch::repo();
    let w0 = Isolation::create(&s2.project(), &s2.worktrees(), "Worker0").unwrap();
    let w2 = Isolation::create(&s2.project(), &s2.worktrees(), "Worker2").unwrap();
    edit(&w0, "b.txt", "L0\n");
    edit(&w2, "c.txt", "L2\n");
    let (group2, tickets2) = OrderedMergeGroup::new(3);
    let mut iter2 = tickets2.into_iter();
    let t0 = iter2.next().unwrap();
    let t1 = iter2.next().unwrap();
    let t2 = iter2.next().unwrap();

    std::thread::scope(|scope| {
        let h0 = scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            t0.finish("Worker0", w0, MergeMode::Patch, true)
        });
        let h1 = scope.spawn(move || {
            // Early abort/failure before lane 0 completes.
            t1.skip("Worker1", "aborted");
        });
        let h2 = scope.spawn(move || t2.finish("Worker2", w2, MergeMode::Patch, true));
        assert!(matches!(h0.join().unwrap().0, Merged::Clean { .. }));
        h1.join().unwrap();
        assert!(matches!(h2.join().unwrap().0, Merged::Clean { .. }));
    });
    assert_eq!(s2.read("b.txt"), "L0\n");
    assert_eq!(s2.read("c.txt"), "L2\n");
    let outcomes2 = group2.outcomes();
    assert!(matches!(&outcomes2[0].status, LaneMergeStatus::Clean { .. }));
    assert!(matches!(&outcomes2[1].status, LaneMergeStatus::Skipped { reason } if reason == "aborted"));
    assert!(matches!(&outcomes2[2].status, LaneMergeStatus::Clean { .. }));
}

#[test]
fn ordered_merge_group_rechecks_abort_after_wait_turn_and_skips_merge() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let s = Scratch::repo();
    let w0 = Isolation::create(&s.project(), &s.worktrees(), "Worker0").unwrap();
    let w1 = Isolation::create(&s.project(), &s.worktrees(), "Worker1").unwrap();
    edit(&w0, "b.txt", "LANE_0\n");
    edit(&w1, "aborted_lane1.txt", "SHOULD_NOT_MERGE\n");

    let aborted = Arc::new(AtomicBool::new(false));
    let (group, tickets) = OrderedMergeGroup::new(2);
    let mut iter = tickets.into_iter();
    let t0 = iter.next().unwrap();
    let t1 = iter.next().unwrap();

    let (m0, m1) = std::thread::scope(|scope| {
        let aborted0 = aborted.clone();
        let h0 = scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            // Simulate user cancellation while lane 1 is blocked in `wait_turn(1)`.
            aborted0.store(true, Ordering::SeqCst);
            t0.finish_with_snapshot("Worker0", w0, MergeMode::Patch, true, false, || false)
        });
        let aborted1 = aborted.clone();
        let h1 =
            scope.spawn(move || t1.finish_with_snapshot("Worker1", w1, MergeMode::Patch, true, true, || aborted1.load(Ordering::SeqCst)));
        (h0.join().unwrap(), h1.join().unwrap())
    });

    assert!(matches!(m0.0, Merged::Clean { .. }), "{:?}", m0.0);
    assert!(matches!(m1.0, Merged::Unmerged { .. }), "aborted lane 1 must not merge: {:?}", m1.0);
    assert!(m1.2.is_none(), "aborted lane 1 must not capture localization snapshot");
    assert_eq!(s.read("b.txt"), "LANE_0\n");
    assert!(!s.project().join("aborted_lane1.txt").exists(), "aborted lane 1 file must not land in main tree");
    let outcomes = group.outcomes();
    assert!(matches!(&outcomes[1].status, LaneMergeStatus::Unmerged { .. }), "{:?}", outcomes);
}

#[test]
fn create_refuses_to_overwrite_active_live_worktree_with_different_case() {
    let s = Scratch::repo();
    let live = Isolation::create(&s.project(), &s.worktrees(), "Fix").unwrap();
    edit(&live, "fix_work.txt", "live edits from Fix\n");

    // Creating a second copy with a case-colliding name must refuse instead of
    // removing `Fix`'s live worktree on case-insensitive filesystems (APFS/NTFS).
    let err = Isolation::create(&s.project(), &s.worktrees(), "fix").map(|_| ()).unwrap_err();
    assert!(err.contains("already has an active copy"), "{err}");
    assert_eq!(fs::read_to_string(live.cwd().join("fix_work.txt")).unwrap(), "live edits from Fix\n");
    assert!(matches!(live.finish(MergeMode::Patch, true), Merged::Clean { .. }));
    assert_eq!(s.read("fix_work.txt"), "live edits from Fix\n");
}

#[test]
fn markers_conflict_writes_markers_and_leaves_no_held_or_saved_duplicate() {
    let s = Scratch::repo();
    let agent_dir = s.dir.join("agent");
    let worktrees = agent_dir.join("worktrees").join("session-markers");
    let worker = Isolation::create(&s.project(), &worktrees, "Worker1").unwrap();
    edit(&worker, "a.txt", "one\nWORKER_LINE\nthree\nfour\nfive\nsix\nseven\n");
    s.write("a.txt", "one\nLEAD_LINE\nthree\nfour\nfive\nsix\nseven\n");

    let merged = worker.finish(MergeMode::Markers, true);
    assert!(matches!(&merged, Merged::Conflict { files, markers: true, .. } if files == &["a.txt"]), "{merged:?}");
    let text = s.read("a.txt");
    assert!(text.contains("<<<<<<< lead\nLEAD_LINE\n") && text.contains("WORKER_LINE\n>>>>>>> Worker1"), "{text}");

    // Conflict markers are already in the lead's tree: nothing must be held or saved
    // for double-application, and no orphaned `.live` or dangling worktree may remain.
    assert!(held_merges(&agent_dir, "session-markers").is_empty());
    assert!(saved_changes(&agent_dir, "session-markers").is_empty());
    assert!(!worktrees.join("Worker1").exists());
    assert!(!worktrees.join("Worker1.json").exists());
    assert!(!worktrees.join("Worker1.live").exists());
    assert!(!worktrees.join("Worker1.patch").exists());
    assert_eq!(run_git(&s.project(), &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1);
}

#[test]
fn failed_finish_never_leaves_orphaned_live_sidecar() {
    // Case A: `merge()` fails (target file path is blocked by a directory in `root`).
    // `.live` must be replaced with `.json` so `held_merges()` surfaces the change cleanly.
    let s = Scratch::repo();
    let agent_dir = s.dir.join("agent");
    let worktrees = agent_dir.join("worktrees").join("session-fail-merge");
    let worker = Isolation::create(&s.project(), &worktrees, "Worker1").unwrap();
    edit(&worker, "blocked", "worker content\n");
    // Force `git apply --check` to fail and enter the 3-way fallback `fs::write`
    // where `root/blocked` is now a non-empty directory (cannot be replaced by a file).
    s.write("blocked/keep.txt", "blocker\n");
    let merged = worker.finish(MergeMode::Patch, true);
    assert!(matches!(merged, Merged::Failed(_)), "expected Merged::Failed, got {merged:?}");
    assert!(!worktrees.join("Worker1.live").exists(), ".live must never be orphaned on Merged::Failed");
    let held = held_merges(&agent_dir, "session-fail-merge");
    assert_eq!(held.len(), 1, "failed merge must be surfaced via held_merges: {held:?}");
    assert_eq!(held[0].worker, "Worker1");
    // Once the blocking directory is removed, the user can cleanly merge it.
    fs::remove_dir_all(s.project().join("blocked")).unwrap();
    assert_eq!(merge_held(&agent_dir, "session-fail-merge", "Worker1").unwrap(), ["blocked"]);
    assert_eq!(s.read("blocked"), "worker content\n");

    // Case B: `changes()` fails because the copy directory disappeared before `finish()`.
    let s2 = Scratch::repo();
    let agent_dir2 = s2.dir.join("agent");
    let worktrees2 = agent_dir2.join("worktrees").join("session-fail-gone");
    let worker2 = Isolation::create(&s2.project(), &worktrees2, "Worker2").unwrap();
    worktree::remove(&s2.project(), &worker2.map.copy);
    let _ = fs::remove_dir_all(&worker2.map.copy);
    let merged2 = worker2.finish(MergeMode::Patch, true);
    assert!(matches!(merged2, Merged::Failed(_)), "expected Merged::Failed, got {merged2:?}");
    assert!(!worktrees2.join("Worker2.live").exists(), ".live must be cleaned when copy is gone");
    assert!(!worktrees2.join("Worker2.json").exists(), "no stale .json for a missing copy");

    // Case C: `changes()` fails while copy directory still exists (e.g. invalid base ref).
    let s3 = Scratch::repo();
    let agent_dir3 = s3.dir.join("agent");
    let worktrees3 = agent_dir3.join("worktrees").join("session-fail-changes");
    let mut worker3 = Isolation::create(&s3.project(), &worktrees3, "Worker3").unwrap();
    edit(&worker3, "a.txt", "edited\n");
    worker3.kind = Kind::Git { base: "0000000000000000000000000000000000000000".into() };
    let merged3 = worker3.finish(MergeMode::Patch, true);
    assert!(matches!(merged3, Merged::Failed(_)), "expected Merged::Failed, got {merged3:?}");
    assert!(!worktrees3.join("Worker3.live").exists(), ".live must not remain orphaned when changes() fails");
    assert!(worktrees3.join("Worker3.json").is_file(), ".json preserves the copy for user inspection/discard");
    discard_held(&agent_dir3, "session-fail-changes", "Worker3").unwrap();
    assert!(!worktrees3.join("Worker3").exists());
}

#[cfg(unix)]
#[test]
fn create_worktree_preserves_symlinks_and_handles_broken_symlinks() {
    use std::os::unix::fs::symlink;

    let s = Scratch::repo();
    // Commit tracked symlinks so we also exercise retargeting and replacing them.
    symlink("a.txt", s.project().join("tracked_link")).unwrap();
    symlink("missing_v1.txt", s.project().join("tracked_broken")).unwrap();
    symlink("a.txt", s.project().join("replaced_by_file")).unwrap();
    run_git(&s.project(), &["add", "tracked_link", "tracked_broken", "replaced_by_file"]);
    run_git(&s.project(), &["commit", "-q", "-m", "add symlinks"]);

    // Modify tracked symlinks and add untracked valid + broken symlinks in `root`.
    fs::remove_file(s.project().join("tracked_link")).unwrap();
    symlink("b.txt", s.project().join("tracked_link")).unwrap();
    fs::remove_file(s.project().join("tracked_broken")).unwrap();
    symlink("missing_v2.txt", s.project().join("tracked_broken")).unwrap();
    fs::remove_file(s.project().join("replaced_by_file")).unwrap();
    s.write("replaced_by_file", "now a regular file\n");
    symlink("a.txt", s.project().join("untracked_link")).unwrap();
    symlink("does_not_exist.txt", s.project().join("untracked_broken")).unwrap();

    let worker = Isolation::create(&s.project(), &s.worktrees(), "SymWorker").unwrap();
    let copy = worker.cwd().to_path_buf();

    for (name, expected_target) in [
        ("tracked_link", "b.txt"),
        ("untracked_link", "a.txt"),
        ("tracked_broken", "missing_v2.txt"),
        ("untracked_broken", "does_not_exist.txt"),
    ] {
        let p = copy.join(name);
        let meta = fs::symlink_metadata(&p).unwrap_or_else(|e| panic!("{name} missing in copy: {e}"));
        assert!(meta.file_type().is_symlink(), "{name} must remain a symlink, not dereferenced");
        assert_eq!(fs::read_link(&p).unwrap(), Path::new(expected_target), "{name} target mismatch");
    }

    let replaced_meta = fs::symlink_metadata(copy.join("replaced_by_file")).unwrap();
    assert!(replaced_meta.file_type().is_file() && !replaced_meta.file_type().is_symlink());
    assert_eq!(fs::read_to_string(copy.join("replaced_by_file")).unwrap(), "now a regular file\n");
    assert_eq!(
        fs::read_to_string(copy.join("a.txt")).unwrap(),
        "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        "replacing symlink with file must not overwrite symlink target a.txt"
    );

    edit(&worker, "c.txt", "sea edited\n");
    let merged = worker.finish(MergeMode::Patch, true);
    assert_eq!(merged, Merged::Clean { root: s.project(), files: vec!["c.txt".into()] });
    assert_eq!(s.read("c.txt"), "sea edited\n");
    assert!(fs::symlink_metadata(s.project().join("untracked_broken")).unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn three_way_fallback_preserves_executable_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let s = Scratch::repo();
    s.write("run.sh", "#!/bin/sh\necho 1\necho 2\necho 3\necho 4\necho 5\necho 6\necho 7\n");
    fs::set_permissions(s.project().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    s.write("helper.sh", "#!/bin/sh\necho helper\n");
    fs::set_permissions(s.project().join("helper.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    run_git(&s.project(), &["add", "run.sh", "helper.sh"]);
    run_git(&s.project(), &["commit", "-q", "-m", "add scripts"]);

    let worker = Isolation::create(&s.project(), &s.worktrees(), "ExecWorker").unwrap();
    // Worker edits line 8 of executable `run.sh`, makes `helper.sh` executable,
    // and creates a brand-new executable script `deploy.sh`.
    edit(&worker, "run.sh", "#!/bin/sh\necho 1\necho 2\necho 3\necho 4\necho 5\necho 6\necho SEVEN\n");
    fs::set_permissions(worker.cwd().join("helper.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    edit(&worker, "deploy.sh", "#!/bin/sh\necho deploy\n");
    fs::set_permissions(worker.cwd().join("deploy.sh"), fs::Permissions::from_mode(0o755)).unwrap();

    // Lead edits line 6 of `run.sh` (within patch context) so `git apply --check`
    // fails and `merge()` takes the 3-way fallback `fs::write` path!
    s.write("run.sh", "#!/bin/sh\necho 1\necho 2\necho 3\necho 4\necho FIVE\necho 6\necho 7\n");
    fs::set_permissions(s.project().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();

    let merged = worker.finish(MergeMode::Patch, true);
    assert!(matches!(merged, Merged::Clean { .. }), "{merged:?}");
    assert_eq!(s.read("run.sh"), "#!/bin/sh\necho 1\necho 2\necho 3\necho 4\necho FIVE\necho 6\necho SEVEN\n");
    for script in ["run.sh", "helper.sh", "deploy.sh"] {
        let mode = fs::metadata(s.project().join(script)).unwrap().permissions().mode();
        assert!(mode & 0o111 != 0, "{script} lost executable permission bits (mode={mode:#o})");
    }

    // Markers conflict on an executable file also preserves `0o755`.
    let worker2 = Isolation::create(&s.project(), &s.worktrees(), "ExecMarkers").unwrap();
    edit(&worker2, "run.sh", "#!/bin/sh\necho WORKER\necho 2\necho 3\necho 4\necho FIVE\necho 6\necho SEVEN\n");
    s.write("run.sh", "#!/bin/sh\necho LEAD\necho 2\necho 3\necho 4\necho FIVE\necho 6\necho SEVEN\n");
    fs::set_permissions(s.project().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();

    let merged2 = worker2.finish(MergeMode::Markers, true);
    assert!(matches!(merged2, Merged::Conflict { markers: true, .. }), "{merged2:?}");
    assert!(s.read("run.sh").contains("<<<<<<< lead"));
    let mode = fs::metadata(s.project().join("run.sh")).unwrap().permissions().mode();
    assert!(mode & 0o111 != 0, "run.sh lost executable bits after markers merge (mode={mode:#o})");
}

#[test]
fn concurrent_create_worktree_and_finish_serialize_cleanly() {
    let s = Scratch::repo();
    let finishers: Vec<Isolation> = (0..4)
        .map(|i| {
            let w = Isolation::create(&s.project(), &s.worktrees(), &format!("Finisher{i}")).unwrap();
            edit(&w, &format!("file_{i}.txt"), &format!("content {i}\n"));
            w
        })
        .collect();

    std::thread::scope(|scope| {
        let mut finish_handles = Vec::new();
        for w in finishers {
            finish_handles.push(scope.spawn(move || w.finish(MergeMode::Patch, true)));
        }
        let mut create_handles = Vec::new();
        for i in 0..4 {
            let s = &s;
            create_handles.push(scope.spawn(move || {
                let w = Isolation::create(&s.project(), &s.worktrees(), &format!("Starter{i}")).unwrap();
                w.finish(MergeMode::Patch, true)
            }));
        }
        for h in finish_handles {
            assert!(matches!(h.join().unwrap(), Merged::Clean { .. }));
        }
        for h in create_handles {
            assert_eq!(h.join().unwrap(), Merged::Nothing);
        }
    });

    for i in 0..4 {
        assert_eq!(s.read(&format!("file_{i}.txt")), format!("content {i}\n"));
    }
}
