//! When the built-in flow lets an agent start a review agent. The lead works
//! alone by default, and a review pays for itself only when the user asked
//! for one or the change is large and risky; below that bar `task` declines
//! the call with a note that tells the agent to check its work itself. A
//! user's flow reviews as it was built to, so this is the built-in flow's
//! rule only.

use std::{path::Path, sync::LazyLock};

use regex::Regex;

use super::{TaskSpec, isolation::git};

/// Existing files changed from which a change counts as large.
pub(crate) const REVIEW_MIN_FILES: usize = 8;
/// Changed lines in existing files from which a change counts as large.
pub(crate) const REVIEW_MIN_LINES: u64 = 400;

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

/// The working tree's change against `HEAD`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Change {
    /// Existing (tracked) files changed.
    pub files: usize,
    /// Lines added and removed in them.
    pub lines: u64,
    /// A changed or new path looks security-sensitive.
    pub sensitive: bool,
}

impl Change {
    /// What `git` sees in `cwd`; nothing outside a repository.
    pub(crate) fn of_tree(cwd: &Path) -> Self {
        let numstat = git(cwd, &["diff", "--numstat", "HEAD"]).unwrap_or_default();
        let untracked = git(cwd, &["ls-files", "--others", "--exclude-standard", "--directory"]).unwrap_or_default();
        Self::parse(&numstat, &untracked)
    }

    /// From `git diff --numstat` (`added<TAB>removed<TAB>path`, `-` for a
    /// binary file) and the untracked paths, one per line.
    fn parse(numstat: &str, untracked: &str) -> Self {
        let mut change = Self::default();
        for line in numstat.lines() {
            let mut fields = line.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next()) else { continue };
            change.files += 1;
            change.lines += added.parse::<u64>().unwrap_or(0) + removed.parse::<u64>().unwrap_or(0);
            change.sensitive |= SENSITIVE.is_match(path);
        }
        change.sensitive |= untracked.lines().any(|path| SENSITIVE.is_match(path));
        change
    }

    fn calls_for_review(&self) -> bool {
        self.files >= REVIEW_MIN_FILES || self.lines >= REVIEW_MIN_LINES || self.sensitive
    }
}

/// The note `task` returns instead of starting `tasks` when one of them is
/// a review agent the work doesn't call for: the user didn't ask for a
/// review (`asked`) and the `change` (read only when needed) is small.
pub(crate) fn review_declined(tasks: &[TaskSpec], asked: bool, change: impl FnOnce() -> Change) -> Option<String> {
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
    let change = change();
    if change.calls_for_review() {
        return None;
    }
    let mut note = format!(
        "Nothing started: {} would review a change that doesn't call for it. A review agent starts only when the \
         user asked for a review, or for a large or risky change ({REVIEW_MIN_FILES} or more existing files, \
         {REVIEW_MIN_LINES} or more changed lines, or security-sensitive code); this one changes {} existing \
         file(s), {} line(s). Check it yourself: run the tests that cover it once, read your diff, then finish.",
        reviews.join(", "),
        change.files,
        change.lines,
    );
    if tasks.len() > reviews.len() {
        note.push_str(" Call `task` again without the review for the other agents.");
    }
    Some(note)
}

/// Why the built-in flow's agent `role` was skipped (the lead handed it
/// nothing), for the run's record of its node. A review agent's says that
/// nothing reviewed the lead's work, and when this team reviews.
pub(crate) fn not_handed_work(role: &str) -> String {
    if REVIEWS.is_match(role) {
        format!(
            "Nothing reviewed the lead's work: it didn't hand it to the {role}. Unless you ask for a review, Default \
             team reviews only a large or risky change ({REVIEW_MIN_FILES} or more existing files, {REVIEW_MIN_LINES} \
             or more changed lines, or security-sensitive code)."
        )
    } else {
        format!(
            "The lead did the work itself and handed none to the {role}: it hands out only independent parts big \
             enough to pay for another agent."
        )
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
        let small = || Change { files: 2, lines: 40, sensitive: false };
        let reviewer = spec("Reviewer1", Some("reviewer"));
        let note = review_declined(std::slice::from_ref(&reviewer), false, small).expect("declined");
        assert!(note.starts_with("Nothing started: Reviewer1 would review"), "{note}");
        assert!(note.contains("2 existing file(s), 40 line(s)") && note.contains("run the tests that cover it once"));
        assert!(!note.contains("without the review"), "no other agents in the call");
        // A worker sent to probe counts; so does reviving a reviewer.
        let prober = spec("SpecProber", Some("worker"));
        let worker = spec("Backend", Some("worker"));
        let mixed = review_declined(&[worker.clone(), prober], false, small).expect("declined");
        assert!(mixed.contains("SpecProber") && mixed.contains("without the review for the other agents"), "{mixed}");
        let revive = TaskSpec { name: None, agent: None, resume: Some("ApiReviewer".into()), ..worker.clone() };
        assert!(review_declined(&[revive], false, small).is_some());
        // Plain workers and runners never read the tree.
        let unread = || -> Change { panic!("the change is read only for a review") };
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
            assert_eq!(review_declined(&reviewer, false, || change.clone()), None, "{change:?}");
        }
    }

    #[test]
    fn the_change_is_read_from_numstat_and_untracked_paths() {
        let change = Change::parse("3\t1\tsrc/lib.rs\n-\t-\tlogo.png\n10\t0\tsrc/main.rs\n", "notes.txt\n");
        assert_eq!(change, Change { files: 3, lines: 14, sensitive: false });
        assert!(Change::parse("1\t1\tsrc/auth/token.rs\n", "").sensitive);
        assert!(Change::parse("", "src/crypto/\n").sensitive);
        assert_eq!(Change::of_tree(&std::env::temp_dir().join("dove-no-such-repo")), Change::default());
    }
}
