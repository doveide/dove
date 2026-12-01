//! The board's model: work items from GitHub issues, `TODO.md`, local
//! branches and pull requests, joined into cards and sorted into the
//! workflow's columns; and the workflow itself (`.dove/flow.json`).

use std::{collections::HashMap, path::Path};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{
    gh::{Check, CheckState, Issue, Pr, PrState, summary, task_list},
    git::{LocalBranch, LocalRepo},
    todo::{TodoEntry, slug},
};

/// The workflow's stages, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Column {
    Backlog,
    InProgress,
    Review,
    Merged,
}

impl Column {
    pub const ALL: [Column; 4] = [Column::Backlog, Column::InProgress, Column::Review, Column::Merged];

    pub fn label(self) -> &'static str {
        match self {
            Column::Backlog => "Backlog",
            Column::InProgress => "In progress",
            Column::Review => "Review",
            Column::Merged => "Merged",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// How the board moves cards: `.dove/flow.json` in the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workflow {
    /// The branch In progress creates: `{id}` is the issue number or item
    /// id, `{slug}` a few words of the title.
    pub branch: String,
    /// Review opens pull requests as drafts.
    pub draft: bool,
    /// How Merged merges: "squash", "merge" or "rebase".
    pub merge: String,
    /// Merging closes the issue (or checks off the `TODO.md` item).
    pub close_issue: bool,
}

impl Default for Workflow {
    fn default() -> Self {
        Self {
            branch: "feat/{id}-{slug}".into(),
            draft: true,
            merge: "squash".into(),
            close_issue: true,
        }
    }
}

pub const WORKFLOW_FILE: &str = ".dove/flow.json";

impl Workflow {
    pub fn load(root: &Path) -> Workflow {
        std::fs::read_to_string(root.join(WORKFLOW_FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// The branch for an item: `id` is its number or id, if it has one.
    pub fn branch_for(&self, id: Option<&str>, title: &str) -> String {
        let slug = slug(title);
        let name = match id {
            Some(id) => self.branch.replace("{id}", &id.to_lowercase()),
            None => self
                .branch
                .replace("{id}-", "")
                .replace("-{id}", "")
                .replace("{id}", ""),
        };
        let name = name.replace("{slug}", if slug.is_empty() { "work" } else { &slug });
        name.trim_matches(['/', '-']).to_string()
    }

    /// The In progress automation chip: "branch feat/<id>-<slug>".
    pub fn branch_chip(&self) -> String {
        format!("branch {}", self.branch.replace("{id}", "<id>").replace("{slug}", "<slug>"))
    }

    /// The Review automation chip: "draft PR + CI".
    pub fn review_chip(&self, ci: &[String]) -> String {
        let pr = if self.draft { "draft PR" } else { "PR" };
        if ci.is_empty() { pr.to_string() } else { format!("{pr} + CI") }
    }

    /// The Merged automation chip: "squash, close".
    pub fn merge_chip(&self) -> String {
        if self.close_issue { format!("{}, close", self.merge) } else { self.merge.clone() }
    }

    pub fn merge_method(&self) -> &str {
        match self.merge.as_str() {
            "merge" | "rebase" => &self.merge,
            _ => "squash",
        }
    }
}

/// The GitHub Actions workflows that run on pull requests ("ci.yml").
pub fn pr_workflows(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join(".github").join("workflows")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
                return None;
            }
            let text = std::fs::read_to_string(entry.path()).ok()?;
            text.contains("pull_request").then_some(name)
        })
        .collect();
    names.sort();
    names
}

/// Where a card's work item comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A GitHub issue.
    Issue(u64),
    /// A `TODO.md` item, by line.
    Todo { line: usize },
    /// A pull request with no issue.
    Pr(u64),
    /// A branch with no issue or PR.
    Branch,
    /// Uncommitted changes on the default branch.
    WorkingTree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub you: bool,
}

impl Person {
    /// The avatar's letter.
    pub fn initial(&self) -> char {
        self.name
            .trim_start_matches("app/")
            .chars()
            .find(|c| c.is_alphanumeric())
            .map_or('?', |c| c.to_ascii_uppercase())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subtask {
    pub text: String,
    pub done: bool,
    /// Its `TODO.md` line, when it can be checked from the board.
    pub line: Option<usize>,
}

/// One card.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// Stable across refreshes: "issue:142", "todo:KES-142", "pr:88",
    /// "branch:feat/x", "worktree".
    pub key: String,
    pub origin: Origin,
    /// "#142", "KES-142", "TODO-3" or the branch's last segment.
    pub id: String,
    pub title: String,
    pub description: String,
    pub subtasks: Vec<Subtask>,
    pub labels: Vec<String>,
    pub person: Option<Person>,
    pub updated: Option<DateTime<Utc>>,
    pub milestone: Option<String>,
    pub column: Column,
    pub branch: Option<LocalBranch>,
    /// The branch's name, also for a PR whose branch is not local.
    pub branch_name: Option<String>,
    pub pr: Option<Pr>,
    /// The issue (or PR) on GitHub.
    pub url: Option<String>,
    /// The issue is closed or the item checked off.
    pub done: bool,
    /// A file the card's work touches, for its icon.
    pub icon_file: Option<String>,
    /// Uncommitted files on the card's branch (when it is checked out).
    pub dirty: usize,
}

impl Card {
    /// The issue number, for a card made from (or linked to) an issue.
    pub fn issue_number(&self) -> Option<u64> {
        match self.origin {
            Origin::Issue(number) => Some(number),
            _ => None,
        }
    }

    /// The id put into a branch name: the issue number or the item's id.
    pub fn branch_id(&self) -> Option<String> {
        match &self.origin {
            Origin::Issue(number) => Some(number.to_string()),
            Origin::Todo { .. } if !self.id.starts_with("TODO-") => Some(self.id.clone()),
            _ => None,
        }
    }
}

/// Which column a work item is in.
///
/// An open PR is in review and a merged one done; a branch is in progress
/// until its work is in the default branch; an item with neither is in the
/// backlog, or done once closed.
pub fn classify(pr: Option<&Pr>, branch: Option<&LocalBranch>, done: bool) -> Column {
    match pr.map(|pr| pr.state) {
        Some(PrState::Merged) => return Column::Merged,
        Some(PrState::Open) => return Column::Review,
        _ => {}
    }
    match branch {
        Some(branch) if branch.merged => Column::Merged,
        Some(_) => Column::InProgress,
        None if done => Column::Merged,
        None => Column::Backlog,
    }
}

/// The issue number a branch name carries: `feat/142-batch`, `fix/142`,
/// `issue-142`, `gh-142`.
pub fn issue_in_branch(name: &str) -> Option<u64> {
    let tail = name.rsplit('/').next().unwrap_or(name);
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    if !digits.is_empty() && tail[digits.len()..].chars().next().is_none_or(|c| c == '-' || c == '_') {
        return digits.parse().ok().filter(|number| *number > 0);
    }
    let lower = tail.to_lowercase();
    for prefix in ["issue-", "issue", "gh-", "#"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty() {
                return digits.parse().ok().filter(|number| *number > 0);
            }
        }
    }
    None
}

/// Issue numbers a PR body says it closes ("Closes #12", "fixes #3").
pub fn closes_in_body(body: &str) -> Vec<u64> {
    let lower = body.to_lowercase();
    let mut out = Vec::new();
    for keyword in ["close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved"] {
        let pattern = format!("{keyword} #");
        let mut from = 0;
        while let Some(at) = lower[from..].find(&pattern) {
            let start = from + at;
            let before_ok = start == 0 || !lower.as_bytes()[start - 1].is_ascii_alphanumeric();
            let digits: String = lower[start + pattern.len()..].chars().take_while(char::is_ascii_digit).collect();
            if before_ok && let Ok(number) = digits.parse::<u64>() && !out.contains(&number) {
                out.push(number);
            }
            from = start + pattern.len();
        }
    }
    out
}

/// Whether `branch` was made for a `TODO.md` item: its last segment (past
/// an id or number) is the item's slug.
pub fn branch_matches_todo(branch: &str, entry: &TodoEntry) -> bool {
    let tail = branch.rsplit('/').next().unwrap_or(branch).to_lowercase();
    if let Some(id) = &entry.id {
        let id = id.to_lowercase();
        if tail == id || tail.starts_with(&format!("{id}-")) {
            return true;
        }
    }
    let slug = slug(&entry.title);
    if slug.is_empty() {
        return false;
    }
    let bare = tail
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches('-');
    bare == slug || tail == slug
}

/// Who "you" are, to tell your cards from others'.
#[derive(Clone, Debug, Default)]
pub struct Me {
    pub login: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
}

impl Me {
    fn person(&self, name: &str, email: Option<&str>) -> Person {
        let eq = |a: &Option<String>, b: &str| a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(b));
        let you = eq(&self.login, name) || eq(&self.name, name) || email.is_some_and(|email| eq(&self.email, email));
        Person { name: name.to_string(), you }
    }
}

/// Everything the cards are made from.
#[derive(Clone, Debug, Default)]
pub struct Sources<'a> {
    pub local: Option<&'a LocalRepo>,
    pub prs: &'a [Pr],
    pub issues: &'a [Issue],
    pub todos: &'a [TodoEntry],
    pub me: Me,
    /// Uncommitted files in the main worktree.
    pub dirty_files: &'a [String],
    /// How many done items (closed issues, merged PRs, checked items) the
    /// Merged column keeps, newest first.
    pub merged_limit: usize,
}

/// The file most of `files` are like (the most common extension), for an
/// icon.
pub fn dominant_file(files: &[String]) -> Option<String> {
    let mut counts: HashMap<&str, (usize, &String)> = HashMap::new();
    for file in files {
        let Some(ext) = Path::new(file).extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        let entry = counts.entry(ext).or_insert((0, file));
        entry.0 += 1;
    }
    counts
        .into_values()
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(a.1)))
        .map(|(_, file)| file.clone())
}

fn branch_tail(name: &str) -> String {
    name.rsplit('/').next().unwrap_or(name).to_string()
}

/// Join the sources into cards, each in its column, in board order.
pub fn build_cards(sources: &Sources) -> Vec<Card> {
    let mut cards: Vec<Card> = Vec::new();
    let empty = Vec::new();
    let branches = sources.local.map_or(&empty, |local| &local.branches);
    let current = sources.local.and_then(|local| local.current.as_deref());
    let default = sources.local.map(|local| local.default_branch.as_str());
    let mut used_branches = vec![false; branches.len()];
    let mut used_issues = vec![false; sources.issues.len()];
    let mut used_todos = vec![false; sources.todos.len()];
    let issue_ix = |number: u64| sources.issues.iter().position(|issue| issue.number == number);
    let dirty_on = |branch: &str| if current == Some(branch) { sources.dirty_files.len() } else { 0 };

    // Pull requests, each with its issue and its local branch.
    for pr in sources.prs {
        if pr.state == PrState::Closed {
            continue;
        }
        let branch_ix = branches.iter().position(|branch| branch.name == pr.head);
        let linked = pr
            .closes
            .iter()
            .copied()
            .chain(closes_in_body(&pr.body))
            .chain(issue_in_branch(&pr.head))
            .find_map(|number| issue_ix(number).filter(|ix| !used_issues[*ix]));
        let branch = branch_ix.map(|ix| {
            used_branches[ix] = true;
            branches[ix].clone()
        });
        let column = classify(Some(pr), branch.as_ref(), false);
        let mut card = match linked {
            Some(ix) => {
                used_issues[ix] = true;
                let mut card = issue_card(&sources.issues[ix], &sources.me);
                // Unassigned, the issue is whoever opened the PR's.
                if sources.issues[ix].assignees.is_empty()
                    && let Some(author) = &pr.author
                {
                    card.person = Some(sources.me.person(author, None));
                }
                card
            }
            None => Card {
                key: format!("pr:{}", pr.number),
                origin: Origin::Pr(pr.number),
                id: format!("#{}", pr.number),
                title: pr.title.clone(),
                description: summary(&pr.body, 280),
                subtasks: tasks(&pr.body),
                labels: pr.labels.clone(),
                person: pr.author.as_deref().map(|author| sources.me.person(author, None)),
                updated: pr.updated,
                milestone: pr.milestone.clone(),
                column,
                branch: None,
                branch_name: None,
                pr: None,
                url: Some(pr.url.clone()),
                done: false,
                icon_file: None,
                dirty: 0,
            },
        };
        card.column = column;
        card.updated = pr.merged_at.or(pr.updated).or(card.updated);
        card.icon_file = branch.as_ref().and_then(|branch| dominant_file(&branch.files));
        card.dirty = dirty_on(&pr.head);
        card.branch_name = Some(pr.head.clone());
        card.branch = branch;
        card.pr = Some(pr.clone());
        cards.push(card);
    }

    // Branches without a PR, with their issue or TODO item.
    for (ix, branch) in branches.iter().enumerate() {
        if used_branches[ix] {
            continue;
        }
        let issue = issue_in_branch(&branch.name).and_then(|number| issue_ix(number).filter(|ix| !used_issues[*ix]));
        let todo = if issue.is_none() {
            sources
                .todos
                .iter()
                .enumerate()
                .find(|(ix, entry)| !used_todos[*ix] && branch_matches_todo(&branch.name, entry))
                .map(|(ix, _)| ix)
        } else {
            None
        };
        let mut card = if let Some(ix) = issue {
            used_issues[ix] = true;
            issue_card(&sources.issues[ix], &sources.me)
        } else if let Some(ix) = todo {
            used_todos[ix] = true;
            todo_card(&sources.todos[ix], &sources.me)
        } else {
            Card {
                key: format!("branch:{}", branch.name),
                origin: Origin::Branch,
                id: branch_tail(&branch.name),
                title: if branch.subject.is_empty() { branch.name.clone() } else { branch.subject.clone() },
                description: String::new(),
                subtasks: Vec::new(),
                labels: Vec::new(),
                person: None,
                updated: None,
                milestone: None,
                column: Column::InProgress,
                branch: None,
                branch_name: None,
                pr: None,
                url: None,
                done: false,
                icon_file: None,
                dirty: 0,
            }
        };
        card.column = classify(None, Some(branch), card.done);
        card.updated = branch.date.max(card.updated);
        // Unassigned work is whoever commits on its branch's.
        let assigned = issue.is_some_and(|ix| !sources.issues[ix].assignees.is_empty())
            || todo.is_some_and(|ix| sources.todos[ix].assignee.is_some());
        if !assigned && !branch.author.is_empty() {
            card.person = Some(sources.me.person(&branch.author, Some(&branch.email)));
        }
        card.icon_file = dominant_file(&branch.files);
        card.dirty = dirty_on(&branch.name);
        card.branch_name = Some(branch.name.clone());
        card.branch = Some(branch.clone());
        cards.push(card);
    }

    // Uncommitted work on the default branch (or a detached HEAD).
    if !sources.dirty_files.is_empty() && (current.is_none() || current == default) {
        let on = current.or(default).unwrap_or("HEAD");
        let count = sources.dirty_files.len();
        cards.push(Card {
            key: "worktree".into(),
            origin: Origin::WorkingTree,
            id: on.to_string(),
            title: format!("Uncommitted changes on {on}"),
            description: format!(
                "{count} {} changed and not committed. Move them to a branch to start the workflow.",
                if count == 1 { "file" } else { "files" }
            ),
            subtasks: Vec::new(),
            labels: Vec::new(),
            person: sources.me.name.as_deref().map(|name| Person { name: name.to_string(), you: true }),
            updated: None,
            milestone: None,
            column: Column::InProgress,
            branch: None,
            branch_name: Some(on.to_string()),
            pr: None,
            url: None,
            done: false,
            icon_file: dominant_file(sources.dirty_files),
            dirty: count,
        });
    }

    // Issues and TODO items nobody works on yet.
    for (ix, issue) in sources.issues.iter().enumerate() {
        if used_issues[ix] || (!issue.open && !issue.completed) {
            continue;
        }
        let mut card = issue_card(issue, &sources.me);
        card.column = classify(None, None, card.done);
        cards.push(card);
    }
    for (ix, entry) in sources.todos.iter().enumerate() {
        if used_todos[ix] {
            continue;
        }
        let mut card = todo_card(entry, &sources.me);
        card.column = classify(None, None, card.done);
        cards.push(card);
    }

    sort(&mut cards, current);
    // The Merged column keeps only the newest few.
    let mut merged = 0;
    cards.retain(|card| {
        if card.column != Column::Merged {
            return true;
        }
        merged += 1;
        merged <= sources.merged_limit.max(1)
    });
    cards
}

fn tasks(body: &str) -> Vec<Subtask> {
    task_list(body)
        .into_iter()
        .map(|(text, done)| Subtask { text, done, line: None })
        .collect()
}

fn issue_card(issue: &Issue, me: &Me) -> Card {
    let person = issue
        .assignees
        .first()
        .or(issue.author.as_ref())
        .map(|name| me.person(name, None));
    Card {
        key: format!("issue:{}", issue.number),
        origin: Origin::Issue(issue.number),
        id: format!("#{}", issue.number),
        title: issue.title.clone(),
        description: summary(&issue.body, 280),
        subtasks: tasks(&issue.body),
        labels: issue.labels.clone(),
        person,
        updated: issue.closed_at.or(issue.updated),
        milestone: issue.milestone.clone(),
        column: Column::Backlog,
        branch: None,
        branch_name: None,
        pr: None,
        url: Some(issue.url.clone()),
        done: !issue.open,
        icon_file: None,
        dirty: 0,
    }
}

fn todo_card(entry: &TodoEntry, me: &Me) -> Card {
    let id = entry.display_id();
    Card {
        key: format!("todo:{}", entry.id.clone().unwrap_or_else(|| slug(&entry.title))),
        origin: Origin::Todo { line: entry.line },
        id,
        title: entry.title.clone(),
        description: entry.description.clone(),
        subtasks: entry
            .subtasks
            .iter()
            .map(|subtask| Subtask {
                text: subtask.text.clone(),
                done: subtask.done,
                line: Some(subtask.line),
            })
            .collect(),
        labels: entry.labels.clone(),
        person: entry.assignee.as_deref().map(|name| me.person(name, None)),
        updated: None,
        milestone: entry.section.clone(),
        column: Column::Backlog,
        branch: None,
        branch_name: None,
        pr: None,
        url: None,
        done: entry.done,
        icon_file: None,
        dirty: 0,
    }
}

/// Board order: by column; the checked-out branch first, then newest first
/// (TODO items keep their file order, after dated cards).
fn sort(cards: &mut [Card], current: Option<&str>) {
    cards.sort_by(|a, b| {
        a.column
            .cmp(&b.column)
            .then_with(|| {
                let on = |card: &Card| card.branch_name.as_deref().is_some_and(|name| Some(name) == current) as u8;
                on(b).cmp(&on(a))
            })
            .then_with(|| b.updated.cmp(&a.updated))
            .then_with(|| match (&a.origin, &b.origin) {
                (Origin::Todo { line: x }, Origin::Todo { line: y }) => x.cmp(y),
                _ => std::cmp::Ordering::Equal,
            })
    });
}

/// The card's checks, worst first: the PR's CI, else (`local`) the local
/// build, check and test runs on its branch.
pub fn card_checks<'a>(card: &'a Card, local: Option<&'a [Check]>) -> &'a [Check] {
    match &card.pr {
        Some(pr) if !pr.checks.is_empty() => &pr.checks,
        _ => local.unwrap_or(&[]),
    }
}

/// How many of `checks` fail.
pub fn failing(checks: &[Check]) -> usize {
    checks.iter().filter(|check| check.state == CheckState::Fail).count()
}

/// "3d", "5h", "12m", "now".
pub fn age(updated: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<String> {
    let elapsed = now.signed_duration_since(updated?);
    let minutes = elapsed.num_minutes().max(0);
    Some(match minutes {
        0 => "now".into(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h", minutes / 60),
        1440..=43199 => format!("{}d", minutes / 1440),
        _ => format!("{}mo", minutes / 43200),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;
    use crate::panes::flow::gh::ReviewDecision;

    fn branch(name: &str, ahead: usize, merged: bool) -> LocalBranch {
        LocalBranch {
            name: name.into(),
            tip: "abc".into(),
            upstream: None,
            gone: false,
            date: None,
            author: "Wren".into(),
            email: "wren@example.com".into(),
            subject: format!("work on {name}"),
            ahead,
            behind: 0,
            merged,
            worktree: None,
            files: vec!["src/queue.cpp".into(), "src/queue.h".into(), "src/frame.cpp".into()],
        }
    }

    fn pr(number: u64, head: &str, state: PrState, closes: Vec<u64>) -> Pr {
        Pr {
            number,
            title: format!("PR {number}"),
            state,
            draft: true,
            head: head.into(),
            base: "main".into(),
            author: Some("wren".into()),
            labels: vec![],
            updated: None,
            merged_at: None,
            url: format!("https://github.com/o/r/pull/{number}"),
            review: ReviewDecision::None,
            checks: vec![],
            closes,
            body: String::new(),
            milestone: None,
        }
    }

    fn issue(number: u64, open: bool) -> Issue {
        Issue {
            number,
            title: format!("Issue {number}"),
            open,
            completed: !open,
            labels: vec!["render".into()],
            author: Some("lark".into()),
            assignees: vec![],
            updated: None,
            closed_at: None,
            url: format!("https://github.com/o/r/issues/{number}"),
            body: "Do it.\n- [x] a\n- [ ] b".into(),
            milestone: None,
        }
    }

    #[test]
    fn classifies_by_pr_then_branch_then_state() {
        let open = pr(1, "x", PrState::Open, vec![]);
        let merged = pr(2, "x", PrState::Merged, vec![]);
        let closed = pr(3, "x", PrState::Closed, vec![]);
        let working = branch("x", 2, false);
        let landed = branch("x", 0, true);
        assert_eq!(classify(Some(&open), Some(&working), false), Column::Review);
        assert_eq!(classify(Some(&merged), None, false), Column::Merged);
        assert_eq!(classify(Some(&closed), Some(&working), false), Column::InProgress);
        assert_eq!(classify(None, Some(&landed), false), Column::Merged);
        assert_eq!(classify(None, Some(&working), true), Column::InProgress);
        assert_eq!(classify(None, None, false), Column::Backlog);
        assert_eq!(classify(None, None, true), Column::Merged);
    }

    #[test]
    fn finds_issue_numbers() {
        assert_eq!(issue_in_branch("feat/142-batch"), Some(142));
        assert_eq!(issue_in_branch("fix/138"), Some(138));
        assert_eq!(issue_in_branch("issue-7-crash"), Some(7));
        assert_eq!(issue_in_branch("gh-12"), Some(12));
        assert_eq!(issue_in_branch("dependabot/go_modules/golang.org/x/sys-0.50.0"), None);
        assert_eq!(issue_in_branch("feat/2fa"), None);
        assert_eq!(issue_in_branch("main"), None);
        assert_eq!(closes_in_body("Fixes #12.\nAlso closes #3, unclosed #9 and resolves #12"), [3, 12]);
    }

    #[test]
    fn matches_branches_to_todo_items() {
        let items = super::super::todo::parse("- [ ] KES-142: Batch queue submits per frame\n- [ ] Fuzz the arena allocator\n");
        assert!(branch_matches_todo("feat/kes-142-batch", &items[0]));
        assert!(branch_matches_todo("feat/fuzz-the-arena", &items[1]));
        assert!(branch_matches_todo("feat/3-fuzz-the-arena", &items[1]));
        assert!(!branch_matches_todo("feat/fuzz", &items[1]));
    }

    #[test]
    fn builds_the_board() {
        let local = LocalRepo {
            default_branch: "main".into(),
            current: Some("feat/142-batch".into()),
            branches: vec![
                branch("feat/142-batch", 3, false),
                branch("fix/138-no-rows", 2, false),
                branch("feat/fuzz-the-arena", 1, false),
                branch("old/landed", 0, true),
                branch("spike", 1, false),
            ],
            default_tip: "def".into(),
            user_name: Some("Wren".into()),
            user_email: Some("wren@example.com".into()),
            github_remote: true,
            remote: Some("origin".into()),
        };
        let prs = vec![
            pr(88, "fix/138-no-rows", PrState::Open, vec![]),
            pr(81, "gone-branch", PrState::Merged, vec![121]),
            pr(70, "abandoned", PrState::Closed, vec![]),
        ];
        let issues = vec![issue(142, true), issue(138, true), issue(121, false), issue(151, true), issue(99, false)];
        let todos = super::super::todo::parse("- [ ] Fuzz the arena allocator #core\n- [ ] Document the frame graph #docs\n- [x] Done thing\n");
        let dirty = vec!["src/queue.cpp".to_string()];
        let cards = build_cards(&Sources {
            local: Some(&local),
            prs: &prs,
            issues: &issues,
            todos: &todos,
            me: Me { login: Some("wren".into()), name: Some("Wren".into()), email: None },
            dirty_files: &dirty,
            merged_limit: 10,
        });
        let at = |key: &str| cards.iter().find(|card| card.key == key).unwrap_or_else(|| panic!("no card {key}"));

        // The open PR carries issue #138 (by its branch) into Review.
        let review = at("issue:138");
        assert_eq!(review.column, Column::Review);
        assert_eq!(review.pr.as_ref().unwrap().number, 88);
        assert_eq!(review.branch_name.as_deref(), Some("fix/138-no-rows"));
        assert_eq!(review.icon_file.as_deref(), Some("src/queue.cpp"));
        // The merged PR closes #121.
        assert_eq!(at("issue:121").column, Column::Merged);
        // A branch carries its issue and the uncommitted files (checked out).
        let progress = at("issue:142");
        assert_eq!(progress.column, Column::InProgress);
        assert_eq!(progress.dirty, 1);
        assert_eq!(progress.subtasks.len(), 2);
        assert!(progress.person.as_ref().unwrap().you, "the branch author is you");
        // A branch made for a TODO item.
        let fuzz = at("todo:fuzz-the-arena");
        assert_eq!(fuzz.column, Column::InProgress);
        assert_eq!(fuzz.labels, ["core"]);
        // A branch of its own.
        assert_eq!(at("branch:spike").column, Column::InProgress);
        assert_eq!(at("branch:old/landed").column, Column::Merged);
        // The backlog: open issue and unworked item; a closed PR is gone.
        assert_eq!(at("issue:151").column, Column::Backlog);
        assert_eq!(at("todo:document-the-frame").column, Column::Backlog);
        assert_eq!(at("todo:done-thing").column, Column::Merged);
        assert_eq!(at("issue:99").column, Column::Merged);
        assert!(!cards.iter().any(|card| card.key == "pr:70" || card.key == "branch:abandoned"));
        // No working-tree card: the changes are on a feature branch.
        assert!(!cards.iter().any(|card| card.key == "worktree"));
        // Columns in order, the checked-out branch first in its column.
        let columns: Vec<Column> = cards.iter().map(|card| card.column).collect();
        assert!(columns.windows(2).all(|pair| pair[0] <= pair[1]));
        let first_progress = cards.iter().find(|card| card.column == Column::InProgress).unwrap();
        assert_eq!(first_progress.key, "issue:142");
    }

    #[test]
    fn uncommitted_work_on_the_default_branch_is_a_card() {
        let local = LocalRepo {
            default_branch: "master".into(),
            current: Some("master".into()),
            ..LocalRepo::default()
        };
        let dirty = vec!["a.rs".to_string(), "b.rs".to_string()];
        let cards = build_cards(&Sources {
            local: Some(&local),
            dirty_files: &dirty,
            merged_limit: 5,
            ..Sources::default()
        });
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].key, "worktree");
        assert_eq!(cards[0].column, Column::InProgress);
        assert_eq!(cards[0].title, "Uncommitted changes on master");
        assert_eq!(cards[0].dirty, 2);
    }

    #[test]
    fn merged_column_is_capped() {
        let issues: Vec<Issue> = (1..=8).map(|number| issue(number, false)).collect();
        let cards = build_cards(&Sources {
            issues: &issues,
            merged_limit: 3,
            ..Sources::default()
        });
        assert_eq!(cards.len(), 3);
    }

    #[test]
    fn workflow_names_branches_and_chips() {
        let workflow = Workflow::default();
        assert_eq!(workflow.branch_for(Some("142"), "Batch queue submits per frame"), "feat/142-batch-queue-submits");
        assert_eq!(workflow.branch_for(Some("KES-7"), "Fix it"), "feat/kes-7-fix-it");
        assert_eq!(workflow.branch_for(None, "Fuzz the arena allocator"), "feat/fuzz-the-arena");
        assert_eq!(workflow.branch_chip(), "branch feat/<id>-<slug>");
        assert_eq!(workflow.review_chip(&["ci.yml".into()]), "draft PR + CI");
        assert_eq!(workflow.review_chip(&[]), "draft PR");
        assert_eq!(workflow.merge_chip(), "squash, close");
        let custom: Workflow = serde_json::from_str(r#"{"merge":"rebase","draft":false}"#).unwrap();
        assert_eq!(custom.branch, "feat/{id}-{slug}");
        assert_eq!(custom.merge_method(), "rebase");
        assert_eq!(custom.review_chip(&["ci.yml".into()]), "PR + CI");
    }

    #[test]
    fn ages_and_dominant_files() {
        let now = DateTime::parse_from_rfc3339("2026-11-10T12:00:00Z").unwrap().with_timezone(&Utc);
        let ago = |minutes: i64| Some(now - chrono::Duration::minutes(minutes));
        assert_eq!(age(ago(0), now).as_deref(), Some("now"));
        assert_eq!(age(ago(5), now).as_deref(), Some("5m"));
        assert_eq!(age(ago(120), now).as_deref(), Some("2h"));
        assert_eq!(age(ago(3 * 1440), now).as_deref(), Some("3d"));
        assert_eq!(age(None, now), None);
        assert_eq!(
            dominant_file(&["a.go".into(), "README.md".into(), "b.go".into()]).as_deref(),
            Some("a.go")
        );
        assert_eq!(dominant_file(&["Makefile".into()]), None);
    }
}
