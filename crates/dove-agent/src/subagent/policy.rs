//! When the built-in flow reviews. The lead works alone by default, and a
//! review pays for itself only when the user asked for one or the change is
//! large and risky. Below that bar `task` declines a review agent with a
//! note that tells the agent to check its work itself; above it, a lead
//! that finishes without one gets Default team's reviewer started on its
//! change ([`reviews_on_its_own`]). A user's flow reviews as it was built
//! to, so this is the built-in flow's rule only.

use std::{path::Path, sync::LazyLock};

use regex::Regex;

use super::{TaskSpec, isolation::git};

/// Files changed or added from which a change counts as large.
pub(crate) const REVIEW_MIN_FILES: usize = 8;
/// Lines changed or added from which a change counts as large.
pub(crate) const REVIEW_MIN_LINES: u64 = 400;
/// A new file larger than this is data, not code: it counts as a file, not
/// for its lines.
const NEW_FILE_MAX_BYTES: u64 = 1 << 20;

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

/// The working tree's change against `HEAD`, new files included.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Change {
    /// Files changed or added (tracked or not).
    pub files: usize,
    /// Lines added and removed in them; a new file's lines all count.
    pub lines: u64,
    /// A changed or new path looks security-sensitive.
    pub sensitive: bool,
}

impl Change {
    /// What `git` sees in `cwd`: tracked changes, staged new files and
    /// untracked ones (a project built from scratch is all new files).
    /// `None` outside a repository, where the change can't be measured.
    pub(crate) fn of_tree(cwd: &Path) -> Option<Self> {
        let untracked = git(cwd, &["ls-files", "--others", "--exclude-standard"]).ok()?;
        // Before the first commit there is no `HEAD`: the index against nothing.
        let numstat = git(cwd, &["diff", "--numstat", "HEAD"])
            .or_else(|_| git(cwd, &["diff", "--numstat", "--cached"]))
            .unwrap_or_default();
        let new: Vec<(&str, u64)> = untracked.lines().map(|path| (path, lines_in(&cwd.join(path)))).collect();
        Some(Self::parse(&numstat, &new))
    }

    /// From `git diff --numstat` (`added<TAB>removed<TAB>path`, `-` for a
    /// binary file) and the untracked files with their lines.
    fn parse(numstat: &str, untracked: &[(&str, u64)]) -> Self {
        let mut change = Self::default();
        for line in numstat.lines() {
            let mut fields = line.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next()) else { continue };
            change.files += 1;
            change.lines += added.parse::<u64>().unwrap_or(0) + removed.parse::<u64>().unwrap_or(0);
            change.sensitive |= SENSITIVE.is_match(path);
        }
        for (path, lines) in untracked {
            change.files += 1;
            change.lines += lines;
            change.sensitive |= SENSITIVE.is_match(path);
        }
        change
    }

    pub(crate) fn calls_for_review(&self) -> bool {
        self.files >= REVIEW_MIN_FILES || self.lines >= REVIEW_MIN_LINES || self.sensitive
    }
}

/// The lines of the new text file at `path`, as `git diff --numstat`
/// counts them; 0 for a binary file, a large one or one that can't be read.
fn lines_in(path: &Path) -> u64 {
    if std::fs::metadata(path).map_or(true, |meta| meta.len() > NEW_FILE_MAX_BYTES) {
        return 0;
    }
    let Ok(bytes) = std::fs::read(path) else { return 0 };
    if bytes.contains(&0) {
        return 0;
    }
    let breaks = bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
    breaks + u64::from(!bytes.is_empty() && !bytes.ends_with(b"\n"))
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
         {REVIEW_MIN_LINES} or more changed lines, or security-sensitive code); this one changes {} file(s), {} \
         line(s). Check it yourself: run the tests that cover it once, read your diff, then finish.",
        reviews.join(", "),
        change.files,
        change.lines,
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

/// What the reviewer that starts by itself is asked to do.
pub(crate) fn review_brief(change: &Change) -> String {
    format!(
        "The lead finished a change on its own: {} file(s) changed or added, {} line(s). Review it: read `git status`, \
         `git diff HEAD` and the new files, run the checks that cover it, then return your verdict with concrete \
         issues (file, line, what is wrong and why).",
        change.files, change.lines,
    )
}

/// What the chat says as that reviewer starts.
pub(crate) fn review_notice(change: &Change) -> String {
    format!(
        "The lead changed {} file(s), {} line(s) without a review: Default team's reviewer checks it, and the lead \
         gets its findings.",
        change.files, change.lines,
    )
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

/// Why the reviewer `role` didn't start on the lead's finished `change`
/// (`None`: outside a repository, where it can't be measured).
pub(crate) fn not_reviewed(role: &str, change: Option<&Change>) -> String {
    match change {
        None => "Nothing reviewed the lead's work: outside a git repository dove can't measure a change, so Default \
                 team reviews only when the lead asks for it."
            .to_owned(),
        Some(change) if change.files == 0 => "Nothing to review: the lead changed no files.".to_owned(),
        Some(change) if change.calls_for_review() => format!("Nothing reviewed the lead's work: the {role} could not start."),
        Some(change) => format!(
            "Nothing reviewed the lead's work: its change ({} file(s), {} line(s)) is below Default team's review \
             bar. Unless you ask for a review, it reviews a change of {REVIEW_MIN_FILES} or more files changed or \
             added, {REVIEW_MIN_LINES} or more changed lines, or security-sensitive code.",
            change.files, change.lines,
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
        let small = || Some(Change { files: 2, lines: 40, sensitive: false });
        let reviewer = spec("Reviewer1", Some("reviewer"));
        let note = review_declined(std::slice::from_ref(&reviewer), false, small).expect("declined");
        assert!(note.starts_with("Nothing started: Reviewer1 would review"), "{note}");
        assert!(note.contains("changes 2 file(s), 40 line(s)") && note.contains("run the tests that cover it once"));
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
    fn the_change_is_read_from_numstat_and_untracked_files() {
        let change = Change::parse("3\t1\tsrc/lib.rs\n-\t-\tlogo.png\n10\t0\tsrc/main.rs\n", &[("notes.txt", 2)]);
        assert_eq!(change, Change { files: 4, lines: 16, sensitive: false });
        assert!(Change::parse("1\t1\tsrc/auth/token.rs\n", &[]).sensitive);
        assert!(Change::parse("", &[("src/crypto/aes.rs", 1)]).sensitive);
        assert_eq!(Change::of_tree(&std::env::temp_dir().join("dove-no-such-repo")), None);
    }

    /// A project built from scratch, all new files and never committed,
    /// is as large as the same change to tracked files: its review starts.
    #[test]
    fn a_project_built_from_scratch_calls_for_review() {
        let dir = std::env::temp_dir().join(format!("dove-review-scratch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        let file = "int line;\n".repeat(75);
        for n in 0..12 {
            std::fs::write(dir.join("src").join(format!("part{n}.c")), &file).unwrap();
        }
        git(&dir, &["add", "src/part0.c"]).unwrap();
        let change = Change::of_tree(&dir).expect("a repository");
        assert_eq!((change.files, change.lines), (12, 900), "{change:?}");
        assert!(reviews_on_its_own(&change, false), "Default team's reviewer starts on it by itself");
        let reviewer = [spec("Reviewer", Some("reviewer"))];
        assert_eq!(review_declined(&reviewer, false, || Change::of_tree(&dir)), None, "a lead asking for a reviewer gets it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The reviewer starts by itself on a large or risky change, or on any
    /// change the user asked to have reviewed; its skipped node says why
    /// it didn't, as it was.
    #[test]
    fn the_reviewer_starts_by_itself_past_the_bar_and_says_why_not_below_it() {
        let small = Change { files: 2, lines: 40, sensitive: false };
        assert!(!reviews_on_its_own(&small, false) && reviews_on_its_own(&small, true));
        assert!(!reviews_on_its_own(&Change::default(), true), "nothing changed: nothing to review");
        assert!(reviews_on_its_own(&Change { files: 9, lines: 551, sensitive: false }, false));
        let below = not_reviewed("reviewer", Some(&small));
        assert!(below.contains("(2 file(s), 40 line(s)) is below Default team's review bar"), "{below}");
        assert_eq!(not_reviewed("reviewer", Some(&Change::default())), "Nothing to review: the lead changed no files.");
        let failed = not_reviewed("reviewer", Some(&Change { files: 9, lines: 551, sensitive: false }));
        assert!(failed.contains("the reviewer could not start"), "{failed}");
        assert!(not_reviewed("reviewer", None).contains("outside a git repository"));
        assert!(not_handed_work("reviewer").contains("the run ended before the lead finished"));
        assert!(not_handed_work("worker").starts_with("The lead did the work itself"));
    }
}
