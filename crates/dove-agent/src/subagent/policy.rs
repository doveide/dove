//! When the built-in flow reviews. The lead works alone by default, and a
//! review pays for itself only when the user asked for one or the change is
//! large and risky. Below that bar `task` declines a review agent with a
//! note that tells the agent to check its work itself; above it, a lead
//! that finishes without one gets Default team's reviewer started on its
//! change ([`reviews_on_its_own`]). A user's flow reviews as it was built
//! to, so this is the built-in flow's rule only.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::UNIX_EPOCH,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use super::{
    TaskSpec,
    isolation::{git, git_env},
};

/// Files changed or added from which a change counts as large.
pub(crate) const REVIEW_MIN_FILES: usize = 8;
/// Lines changed or added from which a change counts as large.
pub(crate) const REVIEW_MIN_LINES: u64 = 400;
/// Folders of caches and installed packages, never the work even where no
/// `.gitignore` says so (dove's task branches leave them out too).
pub const CACHES: [&str; 7] = ["__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", "node_modules", "target", ".venv"];
/// An untracked file larger than this is data, not code: it isn't staged
/// into the object store, but compared by size and time, and counts as a
/// file without lines.
const BIG_FILE_BYTES: u64 = 1 << 20;
/// Untracked files from which a project isn't measured at all: staging
/// them all would hold up every run's start.
pub const UNTRACKED_MAX: usize = 5_000;
/// The changed paths a reviewer's brief names at most.
const BRIEF_PATHS: usize = 40;

/// A prompt asking for a review or an audit (not a "preview").
static ASKS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:review(?:s|ed|er|ers|ing)?|audit(?:s|ed|ing)?|second opinion)\b").expect("valid regex"));
/// A prompt asking the lead to work alone without spawning a team or subagents.
static SOLO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:",
        r"no\s+(?:(?:extra|other)\s+)?(?:team|sub-?agents?|agents?|workers?|helpers?|reviewers?)",
        r"|by\s+yourself",
        r"|(?:do|handle|work|build|write|fix|complete|finish|implement)\s+",
        r"(?:(?:all\s+(?:of\s+)?)?(?:it|this|that)(?:\s+all)?\s+|all\s+|everything\s+)?",
        r"(?:yourself|on\s+your\s+own)",
        r"|work\s+alone",
        r"|(?:don'?t|do\s+not)\s+",
        r"(?:spawn|start|use|spin\s+up|create|launch|invoke|delegate(?:\s+(?:it|this|that|work|anything))?\s+to)\s+",
        r"(?:(?:a|any)\s+)?(?:(?:extra|other)\s+)?(?:team|sub-?agents?|agents?|workers?|helpers?|reviewers?)",
        r"|without\s+",
        r"(?:(?:starting|spawning|using|spinning\s+up|creating|launching|invoking|delegating(?:\s+(?:it|this|that|work|anything))?\s+to)\s+)?",
        r"(?:(?:a|any)\s+)?(?:(?:extra|other)\s+)?(?:team|sub-?agents?|agents?|workers?|helpers?|reviewers?)",
        r")\b",
    ))
    .expect("valid regex")
});
/// A prompt asking the lead to use a team or subagents (clears a previous
/// solo-only flag so subsequent delegation is allowed again).
static TEAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:use|spawn|start|spin\s+up|delegate(?:\s+(?:it|this|work))?\s+to|hand(?:\s+(?:it|this|work))?\s+(?:off|out)\s+to|run\s+with)\s+(?:a\s+|your\s+|the\s+)?(?:team|sub-?agents?|workers?|runners?|agents?|helpers?)\b|\bwith\s+a\s+team\b",
    )
    .expect("valid regex")
});
/// An agent's name that says it reviews, probes or audits
/// (`SpecReviewer`, `ApiProber`, `Audit2`).
static REVIEWS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)review|prob(?:e|er|ing)|audit").expect("valid regex"));
/// A path to security-sensitive code.
static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)auth|crypt|secur|permission|passw|secret|credential|login|payment|billing|sanitiz").expect("valid regex")
});

/// Whether `text`, a prompt, asks for a review.
pub(crate) fn asks_for_review(text: &str) -> bool {
    ASKS.is_match(text)
}

/// Whether `text`, a prompt, asks the lead to work alone without a team or
/// subagents (for example "Do it all yourself, no team").
pub(crate) fn asks_for_solo(text: &str) -> bool {
    SOLO.is_match(text)
}

/// Whether `text`, a prompt, explicitly asks the lead to use a team or
/// subagents (for example "Use a team" or "Delegate this to workers").
pub(crate) fn asks_for_team(text: &str) -> bool {
    TEAM.is_match(text)
}

/// Whether `spec` starts (or revives) an agent that reviews: the
/// `reviewer`, or one whose name says it reviews, probes or audits.
fn is_review(spec: &TaskSpec) -> bool {
    spec.agent.as_deref() == Some("reviewer") || [&spec.name, &spec.resume].into_iter().flatten().any(|name| REVIEWS.is_match(name))
}

/// What changed in the project between two [`Snapshot`]s: the run's own
/// work, not what was already uncommitted when it began.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Change {
    /// Files changed, added or removed.
    pub files: usize,
    /// Lines added in them; a new file's lines all count.
    pub added: u64,
    /// Lines removed in them.
    pub removed: u64,
    /// A changed path looks security-sensitive.
    pub sensitive: bool,
    /// The changed paths, from the repository's root.
    pub paths: Vec<String>,
}

impl Change {
    /// What changed in `cwd` from `before` to `now`.
    fn between(cwd: &Path, before: &Snapshot, now: &Snapshot) -> Option<Self> {
        let args = ["diff", "-z", "--numstat", "--no-renames", "--no-textconv", "--no-ext-diff", &before.tree, &now.tree];
        let numstat = git(cwd, &args).ok()?;
        let entries: Vec<&str> = numstat.split('\0').filter(|entry| !entry.is_empty()).collect();
        let mut candidates: BTreeSet<String> = entries.iter().filter_map(|line| line.splitn(3, '\t').nth(2).map(str::to_owned)).collect();
        for path in before.big.keys().chain(now.big.keys()) {
            if before.big.get(path) != now.big.get(path) {
                candidates.insert(path.clone());
            }
        }
        // Files created before `.gitignore` was added (for example CMake build
        // output) can appear in `before` and vanish from `now` once ignored:
        // exclude untracked paths currently ignored by git so the count matches
        // `git status` / Changes.
        let ignored = ignored_untracked(cwd, &candidates);
        let mut change = Self::parse_entries(entries.into_iter(), &ignored);
        // Big untracked files, by size and time.
        let big: BTreeSet<&String> = before.big.keys().chain(now.big.keys()).collect();
        for path in big {
            if !ignored.contains(path) && before.big.get(path) != now.big.get(path) && !change.paths.contains(path) {
                change.files += 1;
                change.sensitive |= SENSITIVE.is_match(path);
                change.paths.push(path.clone());
            }
        }
        Some(change)
    }

    /// From `git diff --numstat` (`added<TAB>removed<TAB>path`, `-` for a
    /// binary file).
    #[cfg_attr(not(test), allow(dead_code))] // Kept as the convenience wrapper used by tests.
    fn parse(numstat: &str) -> Self {
        Self::parse_entries(numstat.lines(), &BTreeSet::new())
    }

    fn parse_entries<'a>(entries: impl Iterator<Item = &'a str>, ignored: &BTreeSet<String>) -> Self {
        let mut change = Self::default();
        for line in entries {
            let mut fields = line.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next()) else { continue };
            if ignored.contains(path) {
                continue;
            }
            change.files += 1;
            change.added += added.parse::<u64>().unwrap_or(0);
            change.removed += removed.parse::<u64>().unwrap_or(0);
            change.sensitive |= SENSITIVE.is_match(path);
            change.paths.push(path.to_owned());
        }
        change
    }

    /// Lines added and removed.
    pub(crate) fn lines(&self) -> u64 {
        self.added + self.removed
    }

    pub(crate) fn calls_for_review(&self) -> bool {
        self.files >= REVIEW_MIN_FILES || self.lines() >= REVIEW_MIN_LINES || self.sensitive
    }

    /// "1 file, 2 lines".
    pub(crate) fn size(&self) -> String {
        format!("{}, {}", count(self.files as u64, "file", "files"), count(self.lines(), "line", "lines"))
    }

    /// As `git diff --shortstat` says it: "2 files changed, 9 insertions(+),
    /// 1 deletion(-)".
    pub(crate) fn stat(&self) -> String {
        let mut stat = format!("{} changed", count(self.files as u64, "file", "files"));
        if self.added > 0 {
            stat.push_str(&format!(", {}(+)", count(self.added, "insertion", "insertions")));
        }
        if self.removed > 0 {
            stat.push_str(&format!(", {}(-)", count(self.removed, "deletion", "deletions")));
        }
        stat
    }
}

/// `n` `one` or `many`: "1 file", "2 files".
fn count(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// Which of `paths` are currently untracked and matched by git's ignore rules
/// (`git check-ignore` skips tracked paths by default).
fn ignored_untracked(cwd: &Path, paths: &BTreeSet<String>) -> BTreeSet<String> {
    if paths.is_empty() {
        return BTreeSet::new();
    }
    let Ok(top) = git(cwd, &["rev-parse", "--show-toplevel"]) else {
        return BTreeSet::new();
    };
    let top = PathBuf::from(top.trim());
    let mut cmd = std::process::Command::new("git");
    dove_os::spawn::quiet(&mut cmd);
    let mut child = match cmd
        .args(["check-ignore", "-z", "--stdin"])
        .current_dir(&top)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return BTreeSet::new(),
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        for path in paths {
            let _ = stdin.write_all(path.as_bytes());
            let _ = stdin.write_all(b"\0");
        }
    }
    let Ok(output) = child.wait_with_output() else {
        return BTreeSet::new();
    };
    if !output.status.success() {
        return BTreeSet::new();
    }
    String::from_utf8_lossy(&output.stdout).split('\0').filter(|path| !path.is_empty()).map(str::to_owned).collect()
}

/// The project's tree at one moment: tracked files as they are and
/// untracked ones too, ignored files and caches ([`CACHES`]) left out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    /// The git tree id of all but the big untracked files.
    pub tree: String,
    /// Untracked files over [`BIG_FILE_BYTES`], by path from the
    /// repository's root: their size and modification time (ns).
    #[serde(default)]
    pub big: BTreeMap<String, (u64, u64)>,
}

/// The project as a run began, what it measures its change from.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Base {
    Tree(Snapshot),
    /// Too many untracked files to stage: the change isn't measured.
    TooManyUntracked(usize),
}

impl Base {
    /// The project in `cwd` as it is now; `None` outside a repository.
    /// Staged in a scratch copy of the index, so the user's own index is
    /// never touched.
    pub(crate) fn take(cwd: &Path) -> Option<Self> {
        let top = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"]).ok()?.trim());
        let caches: Vec<String> = CACHES.iter().map(|dir| format!(":(top,exclude,glob)**/{dir}/**")).collect();
        let mut list = vec!["ls-files", "-z", "--others", "--exclude-standard", "--", ":/"];
        list.extend(caches.iter().map(String::as_str));
        let untracked = git(&top, &list).ok()?;
        let untracked: Vec<&str> = untracked.split('\0').filter(|path| !path.is_empty()).collect();
        if untracked.len() > UNTRACKED_MAX {
            return Some(Self::TooManyUntracked(untracked.len()));
        }
        let big: BTreeMap<String, (u64, u64)> = untracked
            .iter()
            .filter_map(|path| {
                let meta = std::fs::metadata(top.join(path)).ok().filter(|meta| meta.len() > BIG_FILE_BYTES)?;
                let at = meta.modified().ok().and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map_or(0, |at| at.as_nanos() as u64);
                Some(((*path).to_owned(), (meta.len(), at)))
            })
            .collect();
        let index = top.join(git(&top, &["rev-parse", "--git-path", "index"]).ok()?.trim());
        let scratch = std::env::temp_dir().join(format!("dove-review-{}.index", uuid::Uuid::now_v7()));
        dove_git::worktree::copy_index(&index, &scratch).ok()?;
        let env = [("GIT_INDEX_FILE", scratch.as_os_str())];
        let bigs: Vec<String> = big.keys().map(|path| format!(":(top,exclude,literal){path}")).collect();
        let mut add = vec!["add", "-A", "--", ":/"];
        add.extend(caches.iter().chain(&bigs).map(String::as_str));
        let tree = git_env(&top, &env, &add).and_then(|_| git_env(&top, &env, &["write-tree"]));
        let _ = std::fs::remove_file(&scratch);
        Some(Self::Tree(Snapshot { tree: String::from_utf8_lossy(&tree.ok()?).trim().to_owned(), big }))
    }

    /// As `flow_run_bases` keeps it.
    pub(crate) fn to_text(&self) -> String {
        match self {
            Self::Tree(snapshot) => serde_json::to_string(snapshot).unwrap_or_default(),
            Self::TooManyUntracked(untracked) => json!({ "untracked": untracked }).to_string(),
        }
    }

    /// [`Self::to_text`] read back; a bare tree id (kept before big files
    /// were) is a snapshot without them.
    pub(crate) fn from_text(text: &str) -> Option<Self> {
        match serde_json::from_str::<Json>(text) {
            Ok(Json::Object(base)) if base.contains_key("untracked") => {
                base["untracked"].as_u64().map(|untracked| Self::TooManyUntracked(untracked as usize))
            }
            Ok(snapshot @ Json::Object(_)) => serde_json::from_value(snapshot).ok().map(Self::Tree),
            _ => Some(text.trim())
                .filter(|tree| !tree.is_empty())
                .map(|tree| Self::Tree(Snapshot { tree: tree.to_owned(), big: BTreeMap::new() })),
        }
    }
}

/// What a run's change measured to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Measure {
    Change(Change),
    /// Outside a repository, or the tree couldn't be read.
    Unmeasured,
    /// That many untracked files: too many to stage.
    TooManyUntracked(usize),
}

impl Measure {
    /// What changed in `cwd` since `base`, the project as the run began.
    pub(crate) fn since(cwd: &Path, base: Option<&Base>) -> Self {
        let before = match base {
            None => return Self::Unmeasured,
            Some(Base::TooManyUntracked(untracked)) => return Self::TooManyUntracked(*untracked),
            Some(Base::Tree(before)) => before,
        };
        match Base::take(cwd) {
            Some(Base::Tree(now)) => Change::between(cwd, before, &now).map_or(Self::Unmeasured, Self::Change),
            Some(Base::TooManyUntracked(untracked)) => Self::TooManyUntracked(untracked),
            None => Self::Unmeasured,
        }
    }

    pub(crate) fn change(&self) -> Option<&Change> {
        match self {
            Self::Change(change) => Some(change),
            _ => None,
        }
    }

    pub(crate) fn into_change(self) -> Option<Change> {
        match self {
            Self::Change(change) => Some(change),
            _ => None,
        }
    }
}

/// The note `task` returns instead of starting `tasks` when the user asked
/// the lead to work alone without a team or subagents.
pub(crate) fn solo_declined(tasks: &[TaskSpec], solo: bool) -> Option<String> {
    if !solo || tasks.is_empty() {
        return None;
    }
    Some(
        "Nothing started: the user asked you to work alone without a team or subagents. Do the work yourself instead of calling `task`."
            .to_owned(),
    )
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
/// or the user asked for a review (`asked`) and something changed — unless
/// the user asked the lead to work alone (`solo`).
pub(crate) fn reviews_on_its_own(change: &Change, asked: bool, solo: bool) -> bool {
    !solo && (change.calls_for_review() || (asked && change.files > 0))
}

/// Why the reviewer didn't start when the user asked the lead to work alone.
pub(crate) fn not_reviewed_solo() -> String {
    "Nothing reviewed the lead's work: you asked the lead to work alone without a team.".to_owned()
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
pub(crate) fn unreviewed_notice(measured: &Measure) -> Option<String> {
    let change = measured.change().filter(|change| change.files > 0 && !change.calls_for_review())?;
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

/// Why the reviewer `role` didn't start on the run's change, as `measured`.
pub(crate) fn not_reviewed(role: &str, measured: &Measure) -> String {
    match measured {
        Measure::Unmeasured => "Nothing reviewed the lead's work: outside a git repository dove can't measure a \
                                change, so Default team reviews only when the lead asks for it."
            .to_owned(),
        Measure::TooManyUntracked(untracked) => format!(
            "Nothing reviewed the lead's work: the project has {untracked} untracked files (over {UNTRACKED_MAX}), too \
             many to measure the run's change, so Default team reviews only when the lead asks for it. Adding what \
             doesn't belong in the project to .gitignore brings the review back."
        ),
        Measure::Change(change) if change.files == 0 => "Nothing to review: the lead changed no files.".to_owned(),
        Measure::Change(change) if change.calls_for_review() => format!("Nothing reviewed the lead's work: the {role} could not start."),
        Measure::Change(change) => format!(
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
        TaskSpec { name: Some(name.into()), agent: agent.map(Into::into), task: "t".into(), ..TaskSpec::default() }
    }

    #[test]
    fn prompts_that_ask_for_a_review() {
        assert!(asks_for_review("Please review the auth module"));
        assert!(asks_for_review("Get a reviewer on it") && asks_for_review("AUDIT the deps"));
        assert!(asks_for_review("I'd like a second opinion"));
        assert!(!asks_for_review("Add a preview pane") && !asks_for_review("Fix the failing test"));
    }

    #[test]
    fn prompts_that_ask_to_work_alone_decline_subagents_and_auto_review() {
        assert!(asks_for_solo("Do it all yourself, no team"));
        assert!(asks_for_solo("Do all of this yourself, without starting any workers or team"));
        assert!(asks_for_solo("Do all of this yourself"));
        assert!(asks_for_solo("Handle all of this yourself"));
        assert!(asks_for_solo("Complete everything yourself"));
        assert!(asks_for_solo("Do it all on your own"));
        assert!(asks_for_solo("Work on your own"));
        assert!(asks_for_solo("Do this on your own"));
        assert!(asks_for_solo("Fix the parser by yourself"));
        assert!(asks_for_solo("Implement this without starting any workers or team"));
        assert!(asks_for_solo("Ship it without spawning any subagents"));
        assert!(asks_for_solo("Fix it without using a team"));
        assert!(asks_for_solo("Do it without delegating to agents"));
        assert!(asks_for_solo("Finish without launching workers"));
        assert!(asks_for_solo("Run without spinning up extra sub-agents"));
        assert!(asks_for_solo("Don't launch any workers"));
        assert!(asks_for_solo("Don't delegate to agents"));
        assert!(asks_for_solo("Don't delegate this to workers"));
        assert!(asks_for_solo("Don't invoke any reviewers"));
        assert!(asks_for_solo("Do not start a team"));
        assert!(asks_for_solo("Build the synth. Work alone on this."));
        assert!(asks_for_solo("Don't spawn any workers or reviewers"));
        assert!(asks_for_solo("Handle this yourself without a team"));
        assert!(!asks_for_solo("Build a solo racing game"));
        assert!(!asks_for_solo("Write a parser by itself"));
        assert!(!asks_for_solo("Add a team roster view"));
        assert!(!asks_for_solo("Fix the worker thread leak"));
        assert!(!asks_for_solo("Write a CLI that runs on your own machine"));
        assert!(!asks_for_solo("Parse JSON without using serde"));
        assert!(!asks_for_solo("Run tests without starting the server"));
        assert!(!asks_for_solo("Check how a request without an agent header behaves"));

        let worker = spec("AudioSynth", Some("worker"));
        let reviewer = spec("Reviewer1", Some("reviewer"));
        assert!(solo_declined(std::slice::from_ref(&worker), true).is_some());
        assert!(solo_declined(&[reviewer], true).is_some());
        assert_eq!(solo_declined(&[worker], false), None);

        let large = Change { files: REVIEW_MIN_FILES + 2, added: REVIEW_MIN_LINES + 100, ..Change::default() };
        assert!(!reviews_on_its_own(&large, false, true));
        assert!(!reviews_on_its_own(&large, true, true));

        assert!(asks_for_team("Use a team to split up the work"));
        assert!(asks_for_team("Spawn workers for the parallel modules"));
        assert!(asks_for_team("Delegate this to subagents"));
        assert!(asks_for_team("Run with a team from here"));
        assert!(!asks_for_team("Add a team roster view"));
        assert!(!asks_for_team("Fix the worker thread leak"));
        // Negated team requests still trigger solo precedence over team.
        assert!(asks_for_solo("Don't use a team on this"));
    }

    #[test]
    fn a_small_change_declines_review_agents_and_says_why() {
        let small = || Some(Change { files: 2, added: 40, ..Change::default() });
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
        // Plain workers (including ones named `Verify*`) and runners never read the tree.
        let unread = || -> Option<Change> { panic!("the change is read only for a review") };
        assert_eq!(
            review_declined(
                &[
                    worker.clone(),
                    spec("Finder", Some("runner")),
                    spec("VerifyFix", Some("worker")),
                    spec("VerifyTests", Some("worker")),
                    spec("VerifyScript", Some("worker")),
                    spec("VerifyFix", None),
                ],
                false,
                unread,
            ),
            None
        );
        // Actual review agents and review/audit/probe-named agents are still declined on small changes.
        for review_spec in [
            spec("VerifyFix", Some("reviewer")),
            spec("SpecReviewer", Some("worker")),
            spec("Audit2", Some("worker")),
            spec("ApiProber", Some("worker")),
        ] {
            assert!(review_declined(std::slice::from_ref(&review_spec), false, small).is_some(), "{review_spec:?} should be declined");
        }
    }

    #[test]
    fn asked_for_large_or_sensitive_changes_get_their_review() {
        let reviewer = [spec("Reviewer", Some("reviewer"))];
        assert_eq!(review_declined(&reviewer, true, || panic!("asked: nothing to read")), None);
        for change in [
            Change { files: REVIEW_MIN_FILES, ..Change::default() },
            Change { added: REVIEW_MIN_LINES, ..Change::default() },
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
        assert_eq!((change.files, change.lines(), change.sensitive), (3, 14, false));
        assert_eq!(change.paths, ["src/lib.rs", "logo.png", "src/main.rs"]);
        assert!(Change::parse("1\t1\tsrc/auth/token.rs\n").sensitive);
        assert_eq!(Change { files: 1, added: 2, ..Change::default() }.size(), "1 file, 2 lines");
        assert_eq!(Change { files: 2, added: 1, ..Change::default() }.size(), "2 files, 1 line");
        assert_eq!(change.stat(), "3 files changed, 13 insertions(+), 1 deletion(-)");
        assert_eq!(Change { files: 1, removed: 2, ..Change::default() }.stat(), "1 file changed, 2 deletions(-)");
        assert_eq!(Change { files: 1, ..Change::default() }.stat(), "1 file changed");
        assert_eq!(Base::take(&std::env::temp_dir().join("dove-no-such-repo")), None);
    }

    /// A scratch repository in a folder of its own.
    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-review-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        dir
    }

    /// What changed in `dir` since `base`.
    fn changed(dir: &Path, base: &Base) -> Change {
        Measure::since(dir, Some(base)).into_change().expect("measured")
    }

    /// A project built from scratch, all new files and never committed,
    /// is as large as the same change to tracked files: its review starts.
    #[test]
    fn a_project_built_from_scratch_calls_for_review() {
        let dir = repo("scratch");
        let base = Base::take(&dir).expect("a repository");
        let file = "int line;\n".repeat(75);
        for n in 0..12 {
            std::fs::write(dir.join("src").join(format!("part{n}.c")), &file).unwrap();
        }
        git(&dir, &["add", "src/part0.c"]).unwrap();
        let change = changed(&dir, &base);
        assert_eq!((change.files, change.lines()), (12, 900), "{change:?}");
        assert!(reviews_on_its_own(&change, false, false), "Default team's reviewer starts on it by itself");
        let reviewer = [spec("Reviewer", Some("reviewer"))];
        assert_eq!(review_declined(&reviewer, false, || Some(changed(&dir, &base))), None, "a lead asking for a reviewer gets it");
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
        let base = Base::take(&dir.join("src")).expect("a repository, from a folder in it too");
        // The run: two lines in README.md, and caches a build and tests left.
        std::fs::write(dir.join("README.md"), "# Raytracer\nWrites out.ppm.\n\nBuild with make.\nSee src/.\n").unwrap();
        for cache in ["__pycache__", ".pytest_cache", "node_modules/left-pad", "target/debug"] {
            std::fs::create_dir_all(dir.join(cache)).unwrap();
            std::fs::write(dir.join(cache).join("blob.txt"), "cached\n".repeat(500)).unwrap();
        }
        let measured = Measure::since(&dir, Some(&base));
        let change = measured.change().expect("measured");
        assert_eq!((change.size(), change.paths.clone()), ("1 file, 2 lines".to_owned(), vec!["README.md".to_owned()]), "{change:?}");
        assert_eq!(unreviewed_notice(&measured).as_deref(), Some("Not reviewed: 1 file, 2 lines is below the team's review bar."));
        assert!(not_reviewed("reviewer", &measured).contains("its change (1 file, 2 lines) is below Default team's review bar"));
        assert_eq!(git(&dir, &["diff", "--cached", "--name-only"]).unwrap(), "", "the user's index is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An untracked file over 1 MiB is never put in the object store: it is
    /// compared by size and time, and counts as a file without lines.
    #[test]
    fn big_untracked_files_are_compared_by_size_and_time_not_stored() {
        let dir = repo("big");
        let big = vec![b'x'; (BIG_FILE_BYTES + 1) as usize];
        std::fs::write(dir.join("data.bin"), &big).unwrap();
        let stored = |path: &str| {
            let id = git(&dir, &["hash-object", path]).unwrap();
            git(&dir, &["cat-file", "-e", id.trim()]).is_ok()
        };
        let base = Base::take(&dir).expect("a repository");
        assert!(matches!(&base, Base::Tree(snapshot) if snapshot.big.contains_key("data.bin")), "{base:?}");
        assert_eq!(changed(&dir, &base), Change::default(), "untouched, it isn't the run's");
        // The run grows it and writes another.
        std::fs::write(dir.join("data.bin"), [big.as_slice(), b"more"].concat()).unwrap();
        std::fs::write(dir.join("model.onnx"), &big).unwrap();
        let change = changed(&dir, &base);
        assert_eq!((change.files, change.lines(), change.paths.clone()), (2, 0, vec!["data.bin".to_owned(), "model.onnx".to_owned()]));
        assert!(!stored("data.bin") && !stored("model.onnx"), "neither went into the object store");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A project with more untracked files than dove stages isn't measured,
    /// and the reviewer's node says so; a lead's reviewer isn't refused.
    #[test]
    fn a_project_with_too_many_untracked_files_is_not_measured_and_says_so() {
        let dir = repo("many");
        for n in 0..=UNTRACKED_MAX {
            std::fs::write(dir.join("src").join(format!("{n}.txt")), "x\n").unwrap();
        }
        let base = Base::take(&dir).expect("a repository");
        assert_eq!(base, Base::TooManyUntracked(UNTRACKED_MAX + 1));
        let measured = Measure::since(&dir, Some(&base));
        assert_eq!(measured, Measure::TooManyUntracked(UNTRACKED_MAX + 1));
        let why = not_reviewed("reviewer", &measured);
        assert!(why.contains("the project has 5001 untracked files (over 5000), too many to measure"), "{why}");
        assert_eq!(unreviewed_notice(&measured), None);
        let reviewer = [spec("Reviewer", Some("reviewer"))];
        assert_eq!(review_declined(&reviewer, false, || measured.clone().into_change()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What `flow_run_bases` keeps reads back; a bare tree id (kept before
    /// big files were) is a snapshot without them.
    #[test]
    fn a_base_is_kept_as_text_and_read_back() {
        let snapshot = Snapshot {
            tree: "4b825dc642cb6eb9a060e54bf8d69288fbee4904".into(),
            big: BTreeMap::from([("data.bin".into(), (2_000_000, 7))]),
        };
        for base in [Base::Tree(snapshot), Base::TooManyUntracked(6000)] {
            assert_eq!(Base::from_text(&base.to_text()), Some(base));
        }
        let bare = Base::from_text("4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        assert_eq!(bare, Some(Base::Tree(Snapshot { tree: "4b825dc642cb6eb9a060e54bf8d69288fbee4904".into(), big: BTreeMap::new() })));
    }

    /// The reviewer starts by itself on a large or risky change, or on any
    /// change the user asked to have reviewed; its skipped node says why
    /// it didn't, as it was.
    #[test]
    fn the_reviewer_starts_by_itself_past_the_bar_and_says_why_not_below_it() {
        let small = Change { files: 2, added: 40, ..Change::default() };
        let large = Change { files: 9, added: 551, ..Change::default() };
        assert!(!reviews_on_its_own(&small, false, false) && reviews_on_its_own(&small, true, false));
        assert!(!reviews_on_its_own(&Change::default(), true, false), "nothing changed: nothing to review");
        assert!(reviews_on_its_own(&large, false, false));
        let below = not_reviewed("reviewer", &Measure::Change(small.clone()));
        assert!(below.contains("(2 files, 40 lines) is below Default team's review bar"), "{below}");
        assert_eq!(not_reviewed("reviewer", &Measure::Change(Change::default())), "Nothing to review: the lead changed no files.");
        assert!(not_reviewed("reviewer", &Measure::Change(large.clone())).contains("the reviewer could not start"));
        assert!(not_reviewed("reviewer", &Measure::Unmeasured).contains("outside a git repository"));
        assert!(not_handed_work("reviewer").contains("the run ended before the lead finished"));
        assert!(not_handed_work("worker").starts_with("The lead did the work itself"));
        // The chat says it only of a change the lead made below the bar.
        assert_eq!(
            unreviewed_notice(&Measure::Change(small)).as_deref(),
            Some("Not reviewed: 2 files, 40 lines is below the team's review bar.")
        );
        assert_eq!(unreviewed_notice(&Measure::Change(Change::default())), None);
        assert_eq!(unreviewed_notice(&Measure::Unmeasured), None);
        assert_eq!(
            review_notice(&large),
            "The lead changed 9 files, 551 lines without a review: Default team's reviewer checks it, and the lead gets its findings."
        );
    }

    /// Build files present before `.gitignore` was added are excluded once
    /// ignored, so the measured file count matches `git status` / Changes.
    #[test]
    fn untracked_files_ignored_after_base_are_not_counted_as_changed() {
        let dir = repo("gitignore-build");
        std::fs::create_dir_all(dir.join("build")).unwrap();
        for n in 0..6 {
            std::fs::write(dir.join("build").join(format!("cmake_{n}.txt")), "generated\n").unwrap();
        }
        let base = Base::take(&dir).expect("a repository");
        std::fs::write(dir.join(".gitignore"), "build/\n").unwrap();
        std::fs::write(dir.join("src").join("main.cpp"), "int main() { return 0; }\n").unwrap();
        let change = changed(&dir, &base);
        assert_eq!(change.files, 2, "{change:?}");
        assert_eq!(change.paths, vec![".gitignore".to_owned(), "src/main.cpp".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn change_paths_preserve_spaces_and_special_characters_verbatim() {
        let dir = repo("spaces-unicode");
        let base = Base::take(&dir).expect("a repository");
        std::fs::create_dir_all(dir.join("dir with spaces")).unwrap();
        let rel = "dir with spaces/café [note] 1.txt";
        std::fs::write(dir.join(rel), "hello\n").unwrap();
        let change = changed(&dir, &base);
        assert_eq!(change.paths, vec![rel.to_owned()], "diff -z must not C-quote paths");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
