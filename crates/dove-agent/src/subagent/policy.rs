//! When the built-in flow reviews. The lead works alone by default, and a
//! review pays for itself only when the user asked for one or the change is
//! large and risky. Below that bar `task` declines a review agent with a
//! note that tells the agent to check its work itself; above it, a lead
//! that finishes without one gets Default team's reviewer started on its
//! change ([`reviews_on_its_own`]). A user's flow reviews as it was built
//! to, so this is the built-in flow's rule only.

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;

use super::{
    TaskSpec,
    isolation::{git, git_env},
};

/// Files changed or added from which a change counts as large.
pub(crate) const REVIEW_MIN_FILES: usize = 8;
/// Lines changed or added from which a change counts as large.
pub(crate) const REVIEW_MIN_LINES: u64 = 400;
/// Folders of caches and installed packages, never the work even where no
/// `.gitignore` says so.
const CACHES: [&str; 7] = ["__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", "node_modules", "target", ".venv"];
/// The changed paths a reviewer's brief names at most.
const BRIEF_PATHS: usize = 40;

/// A prompt asking for a review or an audit (not a "preview").
static ASKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:review(?:s|ed|er|ers|ing)?|audit(?:s|ed|ing)?|second opinion)\b").expect("valid regex")
});
/// An agent's name that says it reviews, probes or audits
/// (`SpecReviewer`, `ApiProber`, `Audit2`).
static REVIEWS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)review|prob(?:e|er|ing)|audit|verif").expect("valid regex"));
/// A path to security-sensitive code.
static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)auth|crypt|secur|permission|passw|secret|credential|login|payment|billing|sanitiz")
        .expect("valid regex")
});

/// Whether `text`, a prompt, asks for a review.
pub(crate) fn asks_for_review(text: &str) -> bool {
    ASKS.is_match(text)
}

/// Whether `spec` starts (or revives) an agent that reviews: the
/// `reviewer`, or one whose name says it reviews, probes or audits.
fn is_review(spec: &TaskSpec) -> bool {
    spec.agent.as_deref() == Some("reviewer")
        || [&spec.name, &spec.resume].into_iter().flatten().any(|name| REVIEWS.is_match(name))
}

/// What changed in the project between two [`snapshot`]s: the run's own
/// work, not what was already uncommitted when it began.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Change {
    /// Files changed, added or removed.
    pub files: usize,
    /// Lines added and removed in them; a new file's lines all count.
    pub lines: u64,
    /// A changed path looks security-sensitive.
    pub sensitive: bool,
    /// The changed paths, from the repository's root.
    pub paths: Vec<String>,
}

impl Change {
    /// What changed in `cwd` since `base`, a [`snapshot`] taken when the
    /// run began; `None` when the tree can't be read.
    pub(crate) fn since(cwd: &Path, base: &str) -> Option<Self> {
        let now = snapshot(cwd)?;
        let numstat = git(cwd, &["diff", "--numstat", "--no-renames", "--no-textconv", "--no-ext-diff", base, &now]).ok()?;
        Some(Self::parse(&numstat))
    }

    /// From `git diff --numstat` (`added<TAB>removed<TAB>path`, `-` for a
    /// binary file).
    fn parse(numstat: &str) -> Self {
        let mut change = Self::default();
        for line in numstat.lines() {
            let mut fields = line.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next()) else { continue };
            change.files += 1;
            change.lines += added.parse::<u64>().unwrap_or(0) + removed.parse::<u64>().unwrap_or(0);
            change.sensitive |= SENSITIVE.is_match(path);
            change.paths.push(path.to_owned());
        }
        change
    }

    pub(crate) fn calls_for_review(&self) -> bool {
        self.files >= REVIEW_MIN_FILES || self.lines >= REVIEW_MIN_LINES || self.sensitive
    }

    /// "1 file, 2 lines".
    pub(crate) fn size(&self) -> String {
        format!("{}, {}", count(self.files as u64, "file", "files"), count(self.lines, "line", "lines"))
    }
}

/// `n` `one` or `many`: "1 file", "2 files".
fn count(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// The project's tree in `cwd` as it is now, as a git tree id: tracked
/// files as they are and untracked ones too, ignored files and caches
/// ([`CACHES`]) left out. Staged in a scratch copy of the index, so the
/// user's own index is never touched. `None` outside a repository.
pub(crate) fn snapshot(cwd: &Path) -> Option<String> {
    let index = git(cwd, &["rev-parse", "--git-path", "index"]).ok()?;
    let index = cwd.join(index.trim());
    let scratch: PathBuf = std::env::temp_dir().join(format!("dove-review-{}.index", uuid::Uuid::now_v7()));
    if index.exists() {
        std::fs::copy(&index, &scratch).ok()?;
    }
    let env = [("GIT_INDEX_FILE", scratch.as_os_str())];
    let excludes: Vec<String> = CACHES.iter().map(|dir| format!(":(top,exclude,glob)**/{dir}/**")).collect();
    let mut add = vec!["add", "-A", "--", ":/"];
    add.extend(excludes.iter().map(String::as_str));
    let tree = git_env(cwd, &env, &add).and_then(|_| git_env(cwd, &env, &["write-tree"]));
    let _ = std::fs::remove_file(&scratch);
    Some(String::from_utf8_lossy(&tree.ok()?).trim().to_owned())
}

/// The note `task` returns instead of starting `tasks` when one of them is
/// a review agent the work doesn't call for: the user didn't ask for a
/// review (`asked`) and the `change` (read only when needed) is small. A
/// change that can't be measured (`None`) never declines one.
pub(crate) fn review_declined(tasks: &[TaskSpec], asked: bool, change: impl FnOnce() -> Option<Change>) -> Option<String> {
    if asked {
        return None;
    }
    let reviews: Vec<&str> = tasks
        .iter()
        .filter(|spec| is_review(spec))
        .map(|spec| spec.name.as_deref().or(spec.resume.as_deref()).or(spec.agent.as_deref()).unwrap_or("reviewer"))
        .collect();
    if reviews.is_empty() {
        return None;
    }
    let change = change()?;
    if change.calls_for_review() {
        return None;
    }
    let mut note = format!(
        "Nothing started: {} would review a change that doesn't call for it. A review agent starts only when the \
         user asked for a review, or for a large or risky change ({REVIEW_MIN_FILES} or more files changed or added, \
         {REVIEW_MIN_LINES} or more changed lines, or security-sensitive code); this run's change is {}. Check it \
         yourself: run the tests that cover it once, read your diff, then finish.",
        reviews.join(", "),
        change.size(),
    );
    if tasks.len() > reviews.len() {
        note.push_str(" Call `task` again without the review for the other agents.");
    }
    Some(note)
}

/// Whether a flow node's `role` reviews (Default team's `reviewer`).
pub(crate) fn is_reviewer(role: &str) -> bool {
    REVIEWS.is_match(role)
}

/// Whether Default team's reviewer starts by itself on `change`, the lead's
/// turn done and nothing having reviewed it: the change is large or risky,
/// or the user asked for a review (`asked`) and something changed.
pub(crate) fn reviews_on_its_own(change: &Change, asked: bool) -> bool {
    change.calls_for_review() || (asked && change.files > 0)
}

/// What the reviewer that starts by itself is asked to do: the run's
/// change, by its paths (what was uncommitted before the run isn't its).
pub(crate) fn review_brief(change: &Change) -> String {
    let mut paths = change.paths.iter().take(BRIEF_PATHS).cloned().collect::<Vec<_>>().join(", ");
    if change.paths.len() > BRIEF_PATHS {
        paths.push_str(&format!(" and {} more", change.paths.len() - BRIEF_PATHS));
    }
    format!(
        "The lead finished a change on its own ({}): {paths}. Review those files as they are now: run the checks that \
         cover them, then return your verdict with concrete issues (file, line, what is wrong and why).",
        change.size(),
    )
}

/// What the chat says as that reviewer starts.
pub(crate) fn review_notice(change: &Change) -> String {
    format!("The lead changed {} without a review: Default team's reviewer checks it, and the lead gets its findings.", change.size())
}

/// What the chat says, quietly, of a change the lead made below the review
/// bar; `None` when there is nothing to say (no change, or none measured).
pub(crate) fn unreviewed_notice(change: Option<&Change>) -> Option<String> {
    let change = change.filter(|change| change.files > 0 && !change.calls_for_review())?;
    Some(format!("Not reviewed: {} is below the team's review bar.", change.size()))
}

/// Why the built-in flow's agent `role` was skipped (the lead handed it
/// nothing), for the run's record of its node. A review agent's, when the
/// lead's turn never ended for dove to measure its change ([`not_reviewed`]
/// says why otherwise), says so.
pub(crate) fn not_handed_work(role: &str) -> String {
    if REVIEWS.is_match(role) {
        format!("Nothing reviewed the lead's work: the run ended before the lead finished, so the {role} didn't start.")
    } else {
        format!(
            "The lead did the work itself and handed none to the {role}: it hands out only independent parts big \
             enough to pay for another agent."
        )
    }
}

/// Why the reviewer `role` didn't start on the run's `change` (`None`:
/// outside a repository, where it can't be measured).
pub(crate) fn not_reviewed(role: &str, change: Option<&Change>) -> String {
    match change {
        None => "Nothing reviewed the lead's work: outside a git repository dove can't measure a change, so Default \
                 team reviews only when the lead asks for it."
            .to_owned(),
        Some(change) if change.files == 0 => "Nothing to review: the lead changed no files.".to_owned(),
        Some(change) if change.calls_for_review() => format!("Nothing reviewed the lead's work: the {role} could not start."),
        Some(change) => format!(
            "Nothing reviewed the lead's work: its change ({}) is below Default team's review bar. Unless you ask for \
             a review, it reviews a change of {REVIEW_MIN_FILES} or more files changed or added, {REVIEW_MIN_LINES} or \
             more changed lines, or security-sensitive code.",
            change.size(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn spec(name: &str, agent: Option<&str>) -> TaskSpec {
        TaskSpec {
            name: Some(name.into()),
            agent: agent.map(Into::into),
            task: "t".into(),
            role: None,
            model: None,
            effort: None,
            output_schema: None,
            resume: None,
            isolated: false,
            merge: None,
        }
    }

    #[test]
    fn prompts_that_ask_for_a_review() {
        assert!(asks_for_review("Please review the auth module"));
        assert!(asks_for_review("Get a reviewer on it") && asks_for_review("AUDIT the deps"));
        assert!(asks_for_review("I'd like a second opinion"));
        assert!(!asks_for_review("Add a preview pane") && !asks_for_review("Fix the failing test"));
    }

    #[test]
    fn a_small_change_declines_review_agents_and_says_why() {
        let small = || Some(Change { files: 2, lines: 40, ..Change::default() });
        let reviewer = spec("Reviewer1", Some("reviewer"));
        let note = review_declined(std::slice::from_ref(&reviewer), false, small).expect("declined");
        assert!(note.starts_with("Nothing started: Reviewer1 would review"), "{note}");
        assert!(note.contains("this run's change is 2 files, 40 lines") && note.contains("run the tests that cover it once"), "{note}");
        assert!(!note.contains("without the review"), "no other agents in the call");
        // A worker sent to probe counts; so does reviving a reviewer.
        let prober = spec("SpecProber", Some("worker"));
        let worker = spec("Backend", Some("worker"));
        let mixed = review_declined(&[worker.clone(), prober], false, small).expect("declined");
        assert!(mixed.contains("SpecProber") && mixed.contains("without the review for the other agents"), "{mixed}");
        let revive = TaskSpec { name: None, agent: None, resume: Some("ApiReviewer".into()), ..worker.clone() };
        assert!(review_declined(&[revive], false, small).is_some());
        // Plain workers and runners never read the tree.
        let unread = || -> Option<Change> { panic!("the change is read only for a review") };
        assert_eq!(review_declined(&[worker, spec("Finder", Some("runner"))], false, unread), None);
    }

    #[test]
    fn asked_for_large_or_sensitive_changes_get_their_review() {
        let reviewer = [spec("Reviewer", Some("reviewer"))];
        assert_eq!(review_declined(&reviewer, true, || panic!("asked: nothing to read")), None);
        for change in [
            Change { files: REVIEW_MIN_FILES, ..Change::default() },
            Change { lines: REVIEW_MIN_LINES, ..Change::default() },
            Change { sensitive: true, ..Change::default() },
        ] {
            assert_eq!(review_declined(&reviewer, false, || Some(change.clone())), None, "{change:?}");
        }
        // Outside a repository the change can't be measured: no refusal.
        assert_eq!(review_declined(&reviewer, false, || None), None);
    }

    #[test]
    fn the_change_is_read_from_numstat_and_said_in_words() {
        let change = Change::parse("3\t1\tsrc/lib.rs\n-\t-\tlogo.png\n10\t0\tsrc/main.rs\n");
        assert_eq!((change.files, change.lines, change.sensitive), (3, 14, false));
        assert_eq!(change.paths, ["src/lib.rs", "logo.png", "src/main.rs"]);
        assert!(Change::parse("1\t1\tsrc/auth/token.rs\n").sensitive);
        assert_eq!(Change { files: 1, lines: 2, ..Change::default() }.size(), "1 file, 2 lines");
        assert_eq!(Change { files: 2, lines: 1, ..Change::default() }.size(), "2 files, 1 line");
        assert_eq!(snapshot(&std::env::temp_dir().join("dove-no-such-repo")), None);
    }

    /// A scratch repository in a folder of its own.
    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-review-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        dir
    }

    /// A project built from scratch, all new files and never committed,
    /// is as large as the same change to tracked files: its review starts.
    #[test]
    fn a_project_built_from_scratch_calls_for_review() {
        let dir = repo("scratch");
        let base = snapshot(&dir).expect("a repository");
        let file = "int line;\n".repeat(75);
        for n in 0..12 {
            std::fs::write(dir.join("src").join(format!("part{n}.c")), &file).unwrap();
        }
        git(&dir, &["add", "src/part0.c"]).unwrap();
        let change = Change::since(&dir, &base).expect("a repository");
        assert_eq!((change.files, change.lines), (12, 900), "{change:?}");
        assert!(reviews_on_its_own(&change, false), "Default team's reviewer starts on it by itself");
        let reviewer = [spec("Reviewer", Some("reviewer"))];
        assert_eq!(review_declined(&reviewer, false, || Change::since(&dir, &base)), None, "a lead asking for a reviewer gets it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only what changed since the run began counts: the user's uncommitted
    /// files from before are not the lead's, and caches never count.
    #[test]
    fn only_the_runs_own_change_counts_not_what_was_uncommitted_or_cached() {
        let dir = repo("dirty");
        std::fs::write(dir.join("README.md"), "# Raytracer\n").unwrap();
        git(&dir, &["add", "README.md"]).unwrap();
        git(&dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]).unwrap();
        // Uncommitted before the run: an edit and nine new files.
        std::fs::write(dir.join("README.md"), "# Raytracer\n\nBuild with make.\n").unwrap();
        for n in 0..9 {
            std::fs::write(dir.join("src").join(format!("part{n}.cpp")), "int x;\n".repeat(90)).unwrap();
        }
        let base = snapshot(&dir).expect("a repository");
        // The run: two lines in README.md, and caches a build and tests left.
        std::fs::write(dir.join("README.md"), "# Raytracer\nWrites out.ppm.\n\nBuild with make.\nSee src/.\n").unwrap();
        for cache in ["__pycache__", ".pytest_cache", "node_modules/left-pad", "target/debug"] {
            std::fs::create_dir_all(dir.join(cache)).unwrap();
            std::fs::write(dir.join(cache).join("blob.txt"), "cached\n".repeat(500)).unwrap();
        }
        let change = Change::since(&dir, &base).expect("a repository");
        assert_eq!((change.size(), change.paths.clone()), ("1 file, 2 lines".to_owned(), vec!["README.md".to_owned()]), "{change:?}");
        assert_eq!(unreviewed_notice(Some(&change)).as_deref(), Some("Not reviewed: 1 file, 2 lines is below the team's review bar."));
        assert!(not_reviewed("reviewer", Some(&change)).contains("its change (1 file, 2 lines) is below Default team's review bar"));
        assert_eq!(git(&dir, &["diff", "--cached", "--name-only"]).unwrap(), "", "the user's index is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The reviewer starts by itself on a large or risky change, or on any
    /// change the user asked to have reviewed; its skipped node says why
    /// it didn't, as it was.
    #[test]
    fn the_reviewer_starts_by_itself_past_the_bar_and_says_why_not_below_it() {
        let small = Change { files: 2, lines: 40, ..Change::default() };
        let large = Change { files: 9, lines: 551, ..Change::default() };
        assert!(!reviews_on_its_own(&small, false) && reviews_on_its_own(&small, true));
        assert!(!reviews_on_its_own(&Change::default(), true), "nothing changed: nothing to review");
        assert!(reviews_on_its_own(&large, false));
        let below = not_reviewed("reviewer", Some(&small));
        assert!(below.contains("(2 files, 40 lines) is below Default team's review bar"), "{below}");
        assert_eq!(not_reviewed("reviewer", Some(&Change::default())), "Nothing to review: the lead changed no files.");
        assert!(not_reviewed("reviewer", Some(&large)).contains("the reviewer could not start"));
        assert!(not_reviewed("reviewer", None).contains("outside a git repository"));
        assert!(not_handed_work("reviewer").contains("the run ended before the lead finished"));
        assert!(not_handed_work("worker").starts_with("The lead did the work itself"));
        // The chat says it only of a change the lead made below the bar.
        assert_eq!(unreviewed_notice(Some(&small)).as_deref(), Some("Not reviewed: 2 files, 40 lines is below the team's review bar."));
        assert_eq!(unreviewed_notice(Some(&Change::default())), None);
        assert_eq!(unreviewed_notice(None), None);
        assert_eq!(review_notice(&large), "The lead changed 9 files, 551 lines without a review: Default team's reviewer checks it, and the lead gets its findings.");
    }
}
