//! Work across branches in the Changes view (the sheet "Git: blame,
//! history, branches and pull requests"): the questions asked before a
//! switch with uncommitted changes ("Switch to main?") and before a pull
//! when both sides moved ("main moved on"), opening a pull request with a
//! title and description AI wrote from the commits, the changes put aside
//! (stashes) listed in Branches with Apply and Drop, and two branches
//! compared.

use std::sync::Arc;

use dove_git::branchwork::{self, Comparison, Diverged, Stash};
use dove_git::sync::PullMode;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    input::{Input, InputState, Textarea, TextareaState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ChangesPage, ai,
    menu::{Item, Row},
    model,
    side::{Tab, report},
};
use crate::kit::Control as _;
use crate::{
    github::conversation,
    kit::Btn,
    pages::settings::kit::{checkbox, toggle},
    panes::file_icon,
    settings::store,
    theme::{Tokens, tokens, with_alpha},
};

/// What AI is told when it writes a pull request's title and description.
const PR_SYSTEM: &str = "You write a pull request's title and description from its commits. Answer with the title on the first line (under 70 characters, plain words, no prefix, no trailing period), then a blank line, then the description: two to four short plain lines saying what changed and how it was tested. No headings, no bullets, no Markdown.";

/// A question asked in the middle of the page.
pub enum Ask {
    Switch(SwitchAsk),
    Pull(PullAsk),
    Open(Box<OpenPr>),
}

/// What to do with uncommitted changes on a switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Carry {
    /// They stay changed on the other branch.
    Along,
    /// Put aside (a stash), to bring back from Branches.
    Aside,
    /// Committed on the branch you leave.
    Commit,
}

pub struct SwitchAsk {
    pub branch: String,
    pub remote: bool,
    /// Your changed files, relative with `/`.
    pub files: Vec<String>,
    /// The branch you are on.
    pub from: Option<String>,
    pub carry: Carry,
    /// Pull once switched (the merged card's "Switch to main and pull").
    pub then_pull: bool,
}

pub struct PullAsk {
    pub diverged: Diverged,
    /// Where the upstream lives, as the words say it: "GitHub", "origin".
    pub remote: String,
    /// The upstream branch's own name ("main").
    pub branch: String,
    pub mode: PullMode,
    pub always: bool,
    /// Push once pulled (the push turned away offered Pull, then push).
    pub push: bool,
}

pub struct OpenPr {
    pub head: String,
    pub base: String,
    pub title: Entity<InputState>,
    pub body: Entity<TextareaState>,
    /// AI wrote the text from this many commits.
    pub written_from: Option<usize>,
    pub writing: bool,
    pub reviewers: Vec<String>,
    /// Who can be asked, once read.
    pub people: Option<Vec<String>>,
    pub draft: bool,
    pub prereview: bool,
    pub opening: bool,
}

/// Two branches side by side: `head`'s commits not on `base`, and back.
pub struct Compare {
    pub base: String,
    pub head: String,
    /// A task's worktree with `head` checked out: its files as they are,
    /// committed or not, are compared ([`crate::shell::branches::task_changes`]).
    pub tree: Option<std::path::PathBuf>,
    pub read: Option<Result<Arc<Comparison>, SharedString>>,
    reading: Option<Task<()>>,
}

/// The Changes view's branch work.
#[derive(Default)]
pub struct Work {
    pub ask: Option<Ask>,
    pub stashes: Vec<Stash>,
    pub compare: Option<Compare>,
}

/// When a pull request was merged, as its row says it, in `zone`'s days:
/// "2h ago" today, "yesterday", the weekday within a week ("Sat"), then
/// the date ("Nov 12").
pub fn merged_when<Tz: chrono::TimeZone>(at: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let (day, today) = (at.with_timezone(zone).date_naive(), now.with_timezone(zone).date_naive());
    match (today - day).num_days() {
        days if days <= 0 => model::ago((now - at).num_seconds()),
        1 => "yesterday".into(),
        days if days < 7 => at.with_timezone(zone).format("%a").to_string(),
        _ => at.with_timezone(zone).format("%b %-d").to_string(),
    }
}

/// A stash's age in Branches: "10 min ago", "3 days ago", "last week".
pub fn stash_age(seconds: i64) -> String {
    const DAY: i64 = 86_400;
    match seconds.max(0) {
        s if s < 7 * DAY => model::ago(s),
        s if s < 14 * DAY => "last week".into(),
        s => super::gitkit::long_ago(s),
    }
}

/// "You have 2 changes that aren't committed: lib.rs and Cargo.toml."
pub fn uncommitted_words(files: &[String]) -> String {
    match files.len() {
        1 => format!("You have 1 change that isn't committed: {}.", branchwork::stash_name(files)),
        n => format!("You have {n} changes that aren't committed: {}.", branchwork::stash_name(files)),
    }
}

/// "GitHub has 3 commits you don't. You have 2 it doesn't. They don't
/// touch the same lines."
pub fn diverged_words(diverged: &Diverged, remote: &str) -> String {
    let commits = |n: usize| if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") };
    let theirs = format!("{remote} has {} you don't.", commits(diverged.theirs));
    let ours = format!("You have {} it doesn't.", diverged.ours);
    let lines = if diverged.clean { "They don't touch the same lines." } else { "Some of the same lines changed on both sides." };
    format!("{theirs} {ours} {lines}")
}

/// AI's answer as a pull request's (title, description).
pub fn pr_text(answer: &str) -> (String, String) {
    let answer = answer.trim().trim_start_matches("```").trim();
    let mut lines = answer.lines();
    let title = lines
        .next()
        .unwrap_or_default()
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_start_matches("Title:")
        .trim()
        .trim_matches('"')
        .trim_end_matches('.')
        .trim()
        .to_owned();
    let body: Vec<&str> = lines.map(str::trim_end).collect();
    let body = body.join("\n").trim().trim_start_matches("Description:").trim().trim_end_matches("```").trim().to_owned();
    (title, body)
}

/// What AI reads to write the pull request: each commit's message, oldest
/// first, and the files with their lines added and removed.
pub fn pr_prompt(messages: &[String], files: &Comparison) -> String {
    let mut prompt = String::from("Commits, oldest first:\n");
    for message in messages {
        prompt.push_str("---\n");
        prompt.push_str(message.trim());
        prompt.push('\n');
    }
    prompt.push_str("\nFiles changed:\n");
    for file in &files.files {
        prompt.push_str(&format!("{} +{} -{}\n", file.path, file.added, file.removed));
    }
    prompt
}

impl ChangesPage {
    /// The checked-out branch: as Branches read it, else as the project's
    /// last git status read it (none of its own: stashes ask in render).
    fn current_branch_name(&self, cx: &App) -> Option<String> {
        if let Some(Ok(branches)) = &self.side.branches {
            return branches.local.iter().find(|branch| branch.current).map(|branch| branch.name.clone());
        }
        self.deps.project.read(cx).git().map(|state| state.branch.name.clone()).filter(|name| !name.is_empty() && name != "HEAD")
    }

    /// Switch to `branch`; with changes not committed, ask what to do with
    /// them first. `then_pull`: pull once there (asking how when both sides
    /// moved).
    pub(super) fn ask_switch(&mut self, branch: String, remote: bool, then_pull: bool, window: &mut Window, cx: &mut Context<Self>) {
        let groups = self.groups(cx);
        let files: Vec<String> = self.mine(&groups, cx).iter().map(|file| file.path.clone()).collect();
        let mut ask = SwitchAsk { branch, remote, files, from: None, carry: Carry::Along, then_pull };
        if ask.files.is_empty() {
            return self.switch_carrying(ask, window, cx);
        }
        ask.from = self.current_branch_name(cx);
        self.side.work.ask = Some(Ask::Switch(ask));
        cx.notify();
    }

    fn switch_carrying(&mut self, ask: SwitchAsk, window: &mut Window, cx: &mut Context<Self>) {
        let SwitchAsk { branch, remote, files, carry, then_pull, .. } = ask;
        self.side.branches = None;
        let message = self.commit.message.read(cx).value().trim().to_string();
        let style = self.root.as_deref().map(crate::pages::settings::git::message_style).unwrap_or_default();
        self.run_git(
            "Switching",
            move |root| {
                // Refused before anything is put aside or committed for it.
                if let Some(problem) = branchwork::switch_problem(&root, &branch, remote) {
                    anyhow::bail!(problem);
                }
                let carried = match carry {
                    Carry::Along => branchwork::Carried::Along,
                    Carry::Aside => {
                        branchwork::stash_push(&root, &branchwork::stash_name(&files), &files)?;
                        branchwork::Carried::Stashed
                    }
                    Carry::Commit => {
                        dove_git::stage(&root, &files)?;
                        let message = if message.is_empty() {
                            let staged = dove_git::sync::staged_patch(&root)?;
                            ai::commit_message(&dove_agents::native::complete(
                                ai::ROLE,
                                ai::commit_system(&style),
                                &ai::commit_prompt(&staged),
                            )?)
                        } else {
                            message
                        };
                        let (before, _) = dove_git::sync::head_now(&root);
                        dove_git::commit(&root, &message, false)?;
                        branchwork::Carried::Committed(dove_git::sync::Made::now(&root, before, false)?)
                    }
                };
                branchwork::switch_carried(&root, &branch, remote, &carried)?;
                // What to pull is asked against GitHub as it is now.
                if then_pull {
                    dove_git::stack::fetch(&root)?;
                }
                Ok(())
            },
            move |this, result, window, cx| match result {
                Ok(()) => {
                    this.forget_branches();
                    if carry == Carry::Commit {
                        this.commit.message.update(cx, |message, cx| message.set_value("", window, cx));
                    }
                    this.read_stashes(cx);
                    if then_pull {
                        this.ask_pull(false, window, cx);
                    }
                }
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }

    /// Pull; when both sides moved and Settings › Git says to ask, ask how.
    /// The status bar's branch popup pulls through here too.
    pub(crate) fn ask_pull(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if !crate::pages::settings::git::pull_asks(&root) {
            return self.pull(push, window, cx);
        }
        let job = cx.background_executor().spawn(async move {
            let diverged = branchwork::diverged(&root).ok().flatten()?;
            let upstream = dove_git::sync::upstream(&root)?;
            let (remote, branch) = upstream.split_once('/').map(|(remote, branch)| (remote.to_owned(), branch.to_owned()))?;
            let url = branchwork::remote_url(&root, &remote).unwrap_or_default();
            Some((diverged, if url.contains("github.com") { "GitHub".to_owned() } else { remote }, branch))
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = job.await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Some((diverged, remote, branch)) => {
                    let mode = if diverged.clean { PullMode::Rebase } else { PullMode::Merge };
                    this.side.work.ask = Some(Ask::Pull(PullAsk { diverged, remote, branch, mode, always: false, push }));
                    cx.notify();
                }
                None => this.pull(push, window, cx),
            });
        })
        .detach();
    }

    fn pull_as(&mut self, mode: PullMode, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.run_git(
            "Pulling",
            move |root| dove_git::sync::pull(&root, mode),
            move |this, result, window, cx| match result {
                Ok(dove_git::sync::Pulled::Conflicts(_)) => {}
                Ok(_) if push => this.push(window, cx),
                Ok(_) => {}
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }

    /// Open a pull request for the checked-out branch: AI writes its title
    /// and description from the commits.
    pub(super) fn ask_open_pr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(head) = self.current_branch_name(cx) else {
            Self::fail(window, cx, "Check out a branch first: a pull request is opened from one.");
            return;
        };
        let base = dove_git::stack::trunk(&root).ok().flatten().unwrap_or_else(|| "main".to_owned());
        if head == base {
            Self::fail(window, cx, format!("You're on {base}. Make a branch for the change, then open a pull request from it."));
            return;
        }
        // GitHub takes one open pull request per branch: New shows that one.
        if let super::side::Prs::Read(inbox) = &self.side.prs
            && let Some(number) = inbox.mine.iter().find(|pr| pr.head == head && pr.merged.is_none()).map(|pr| pr.number)
        {
            self.open_pull(number, cx);
            return;
        }
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let body = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10).placeholder("What changed and how it was tested"));
        self.side.work.ask = Some(Ask::Open(Box::new(OpenPr {
            head,
            base,
            title,
            body,
            written_from: None,
            writing: false,
            reviewers: Vec::new(),
            people: None,
            draft: false,
            prereview: true,
            opening: false,
        })));
        self.write_pr_text(window, cx);
        let job = cx.background_executor().spawn(async move { conversation::collaborators(&root) });
        cx.spawn(async move |this, cx| {
            let people = job.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if let Some(Ask::Open(open)) = &mut this.side.work.ask {
                    open.people = Some(people);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// AI (re)writes the pull request's title and description.
    fn write_pr_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(Ask::Open(open)) = &mut self.side.work.ask else { return };
        if open.writing {
            return;
        }
        open.writing = true;
        let (base, head) = (open.base.clone(), open.head.clone());
        // What the boxes held: text typed while AI writes stays.
        let (title_was, body_was) = (open.title.read(cx).value().to_string(), open.body.read(cx).value().to_string());
        let asked = (base.clone(), head.clone());
        let job = cx.background_executor().spawn(async move {
            // Against the base as GitHub has it, when it is known here.
            let remote_base = format!("origin/{base}");
            let base = if branchwork::exists(&root, &remote_base) { remote_base } else { base };
            let ids = branchwork::commits_between(&root, &base, &head);
            if ids.is_empty() {
                return Err(format!("{head} has no commits that {base} doesn't."));
            }
            let messages: Vec<String> =
                ids.iter().rev().filter_map(|id| dove_git::log::commit_detail(&root, id).ok()).map(|detail| detail.message).collect();
            let files = branchwork::compare(&root, &base, &head).map_err(|error| format!("{error:#}"))?;
            let answer =
                dove_agents::native::complete(ai::ROLE, PR_SYSTEM, &pr_prompt(&messages, &files)).map_err(|error| format!("{error:#}"))?;
            Ok((pr_text(&answer), ids.len()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let written = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(Ask::Open(open)) = &mut this.side.work.ask else { return };
                // The dialog was closed and opened for other branches since.
                if (&open.base, &open.head) != (&asked.0, &asked.1) {
                    return;
                }
                open.writing = false;
                match written {
                    Ok(((title, body), commits)) => {
                        if open.title.read(cx).value() == title_was.as_str() {
                            open.title.update(cx, |input, cx| input.set_value(title, window, cx));
                        }
                        if open.body.read(cx).value() == body_was.as_str() {
                            open.body.update(cx, |input, cx| input.set_value(body, window, cx));
                        }
                        open.written_from = Some(commits);
                    }
                    Err(error) => Self::fail(window, cx, error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Push the branch if GitHub doesn't have it all, open the pull request,
    /// show it, and pre-review it when asked.
    fn open_pr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(Ask::Open(open)) = &mut self.side.work.ask else { return };
        let title = open.title.read(cx).value().trim().to_string();
        if title.is_empty() || open.opening {
            open.title.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        open.opening = true;
        let body = open.body.read(cx).value().to_string();
        let (head, base, draft, reviewers, prereview) =
            (open.head.clone(), open.base.clone(), open.draft, open.reviewers.clone(), open.prereview);
        let job = cx.background_executor().spawn(async move {
            if branchwork::unpushed(&root) {
                dove_git::sync::push(&root).map_err(|error| format!("{error:#}"))?;
            }
            conversation::create(&root, &head, &base, &title, &body, draft, &reviewers)
                .map_err(|error| error.to_string())
                .map(|number| (number, title))
        });
        cx.spawn_in(window, async move |this, cx| {
            let opened = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match opened {
                    Ok((number, title)) => {
                        this.side.work.ask = None;
                        this.side.tab = Tab::PullRequests;
                        this.read_prs(cx);
                        this.open_pull(number, cx);
                        if prereview {
                            this.prereview(number, title, window, cx);
                        }
                    }
                    Err(error) => {
                        if let Some(Ask::Open(open)) = &mut this.side.work.ask {
                            open.opening = false;
                        }
                        Self::fail(window, cx, error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Reviewers' + Add: who can be asked, in a menu.
    fn add_reviewer_menu(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(Ask::Open(open)) = &self.side.work.ask else { return };
        let me = match &self.side.prs {
            super::side::Prs::Read(inbox) => Some(inbox.login.clone()),
            _ => None,
        };
        let rows: Vec<Row> = match &open.people {
            None => vec![Row::Item(Item::new("Reading who can review\u{2026}", |_, _, _, _| {}))],
            Some(people) => {
                let free: Vec<String> =
                    people.iter().filter(|login| !open.reviewers.contains(login) && Some(*login) != me.as_ref()).cloned().collect();
                if free.is_empty() {
                    vec![Row::Item(Item::new("Nobody else can review here", |_, _, _, _| {}))]
                } else {
                    free.into_iter()
                        .map(|login| {
                            let label = login.clone();
                            Row::Item(Item::new(label, move |this, _, _, cx| {
                                if let Some(Ask::Open(open)) = &mut this.side.work.ask
                                    && !open.reviewers.contains(&login)
                                {
                                    open.reviewers.push(login.clone());
                                }
                                cx.notify();
                            }))
                        })
                        .collect()
                }
            }
        };
        self.open_menu(at, 200., rows, cx);
    }

    /// The stashes, read again (after a switch, Apply or Drop).
    pub(super) fn read_stashes(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let job = cx.background_executor().spawn(async move { branchwork::stashes(&root).unwrap_or_default() });
        cx.spawn(async move |this, cx| {
            let stashes = job.await;
            let _ = this.update(cx, |this, cx| {
                this.side.work.stashes = stashes;
                cx.notify();
            });
        })
        .detach();
    }

    /// Drop asks first: what was put aside is gone with it.
    fn ask_drop_stash(&mut self, stash: Stash, window: &mut Window, cx: &mut Context<Self>) {
        let asked = crate::chrome::confirm::Confirm::new(format!("Drop “{}”?", stash.name))
            .detail("The changes put aside are thrown away.")
            .danger("Drop")
            .cancel("Keep")
            .ask(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if asked.await == Some(0) {
                let _ = this.update_in(cx, |this, window, cx| this.apply_stash(stash, true, window, cx));
            }
        })
        .detach();
    }

    fn apply_stash(&mut self, stash: Stash, drop: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.run_git(
            if drop { "Dropping" } else { "Applying" },
            move |root| if drop { branchwork::stash_drop(&root, &stash) } else { branchwork::stash_apply(&root, &stash) },
            |this, result, window, cx| {
                this.read_stashes(cx);
                report(this, result, window, cx);
            },
            window,
            cx,
        );
    }

    /// Compare the checked-out branch with `other`.
    pub(super) fn compare_with(&mut self, other: String, cx: &mut Context<Self>) {
        let Some(head) = self.current_branch_name(cx) else { return };
        self.side.work.compare = Some(Compare { base: other, head, tree: None, read: None, reading: None });
        self.read_compare(cx);
    }

    /// Show Branches comparing `head` with `base`: a task's branch with the
    /// one it started from, and what its worktree `tree` holds uncommitted.
    pub(super) fn compare_branches(&mut self, base: String, head: String, tree: Option<std::path::PathBuf>, cx: &mut Context<Self>) {
        self.mode = super::Mode::Changes;
        self.side.tab = super::side::Tab::Branches;
        self.side.branches = None;
        self.side.work.compare = Some(Compare { base, head, tree, read: None, reading: None });
        self.read_compare(cx);
    }

    fn read_compare(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(compare) = &mut self.side.work.compare else { return };
        compare.read = None;
        let (base, head, tree) = (compare.base.clone(), compare.head.clone(), compare.tree.clone());
        let job = cx.background_executor().spawn(async move {
            match tree {
                Some(tree) => crate::shell::branches::task_changes(&tree),
                None => branchwork::compare(&root, &base, &head),
            }
        });
        compare.reading = Some(cx.spawn(async move |this, cx| {
            let read = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(compare) = &mut this.side.work.compare {
                    compare.reading = None;
                    compare.read = Some(read.map(Arc::new).map_err(|error| format!("{error:#}").into()));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Put aside · 2, for Branches.
    pub(super) fn render_stashes(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        if self.side.work.stashes.is_empty() {
            return None;
        }
        let current = self.current_branch_name(cx);
        let now = super::gitkit::now_unix();
        let mut section = div().flex().flex_col().child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .pt(px(12.))
                .pb(px(4.))
                .px(px(14.))
                .child(crate::kit::section_label(format!("Put aside \u{b7} {}", self.side.work.stashes.len()), t.text_muted)),
        );
        for stash in &self.side.work.stashes {
            let (index, apply, dropped) = (stash.index, stash.clone(), stash.clone());
            let name = match &stash.branch {
                Some(branch) if Some(branch) != current.as_ref() => format!("{}, from {branch}", stash.name),
                _ => stash.name.clone(),
            };
            let files = if stash.files == 1 { "1 file".to_owned() } else { format!("{} files", stash.files) };
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .py(px(9.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(Icon::new(IconName::ArrowDown).size(px(12.)).text_color(t.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().line_clamp(2).text_size(px(12.5)).line_height(px(17.)).text_color(t.text).child(name))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(t.text_muted)
                                    .child(format!("{} \u{b7} {files}", stash_age(now - stash.time))),
                            ),
                    )
                    .child(
                        Btn::new(("changes-stash-apply", index), "Apply")
                            .on_click(cx.listener(move |this, _, window, cx| this.apply_stash(apply.clone(), false, window, cx))),
                    )
                    .child(
                        div()
                            .id(("changes-stash-drop", index))
                            .control(accesskit::Role::Button, "Drop", t)
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(|this| this.text_color(t.text))
                            .on_click(cx.listener(move |this, _, window, cx| this.ask_drop_stash(dropped.clone(), window, cx)))
                            .child("Drop"),
                    ),
            );
        }
        Some(section)
    }

    /// The comparison at the top of Branches.
    pub(super) fn render_compare(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let compare = self.side.work.compare.as_ref()?;
        let mono = |text: &str| div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text).child(text.to_owned());
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(38.))
            .px(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(Icon::new(IconName::GitCompare).size(px(12.)).text_color(t.text_secondary))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(mono(&compare.head).min_w_0().truncate())
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child("compared with"))
                    .child(mono(&compare.base).flex_none()),
            )
            .child(div().flex_none().w(px(4.)))
            .child(
                div()
                    .id("changes-compare-swap")
                    .control(accesskit::Role::Button, "Swap", t)
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.8))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(compare) = &mut this.side.work.compare {
                            std::mem::swap(&mut compare.base, &mut compare.head);
                            // Swapped, it compares the two branches only.
                            compare.tree = None;
                        }
                        this.read_compare(cx);
                    }))
                    .child("Swap"),
            )
            .child(
                div()
                    .id("changes-compare-close")
                    .control(accesskit::Role::Button, "Close the comparison", t)
                    .flex_none()
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.8))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.side.work.compare = None;
                        cx.notify();
                    }))
                    .child(Icon::new(IconName::X).size(px(13.)).text_color(t.text_muted)),
            );
        let card = div()
            .flex()
            .flex_col()
            .mx(px(12.))
            .mt(px(8.))
            .rounded(px(10.))
            .bg(t.chrome_bg)
            .border_1()
            .border_color(t.border_subtle)
            .overflow_hidden()
            .child(head);
        let card = match &compare.read {
            None => card.child(div().p(px(12.)).child(crate::kit::skeleton("changes-compare-skeleton", relative(0.6).into(), 10., t, cx))),
            Some(Err(error)) => card.child(div().p(px(12.)).text_size(px(12.)).text_color(t.text_muted).child(error.clone())),
            Some(Ok(comparison)) => {
                let commits = |n: usize| if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") };
                let mut card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .py(px(10.))
                        .px(px(12.))
                        .border_b_1()
                        .border_color(t.border_subtle)
                        .child(div().text_size(px(12.5)).text_color(t.text).child(format!("{} ahead", commits(comparison.ahead))))
                        .child(div().text_size(px(12.5)).text_color(t.text_muted).child(format!("{} behind", comparison.behind)))
                        .child(div().flex_1())
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!(
                            "{} \u{b7} +{} \u{2212}{}",
                            model::files(comparison.files.len()),
                            comparison.added(),
                            comparison.removed()
                        ))),
                );
                for file in &comparison.files {
                    let (name, folder) = model::name_and_folder(&file.path);
                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .py(px(7.))
                            .px(px(12.))
                            .child(file_icon(std::path::Path::new(&file.path), t.text_secondary, t).size(px(14.)))
                            .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(name))
                            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(folder))
                            .child(div().flex_1())
                            .child(div().flex_none().text_size(px(11.5)).text_color(t.green).child(format!("+{}", file.added)))
                            .child(div().flex_none().text_size(px(11.5)).text_color(t.red).child(format!("\u{2212}{}", file.removed))),
                    );
                }
                card
            }
        };
        Some(card)
    }

    /// The question asked, over the page.
    pub(super) fn render_ask(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let card = match self.side.work.ask.as_ref()? {
            Ask::Switch(ask) => self.render_switch_ask(ask, &t, cx),
            Ask::Pull(ask) => self.render_pull_ask(ask, &t, cx),
            Ask::Open(open) => self.render_open_pr(open, &t, cx),
        };
        Some(
            deferred(div().id("changes-ask-layer").absolute().inset_0().flex().items_center().justify_center().occlude().child(card))
                .into_any_element(),
        )
    }

    fn close_ask(&mut self, cx: &mut Context<Self>) {
        self.side.work.ask = None;
        cx.notify();
    }

    fn render_switch_ask(&self, ask: &SwitchAsk, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let local = if ask.remote { ask.branch.split_once('/').map_or(ask.branch.as_str(), |(_, name)| name) } else { ask.branch.as_str() };
        // Paused ones go on there once resumed.
        let counts = crate::tasks::counts_of(Some(self.deps.project.read(cx).root()), cx);
        let agents = counts.working + counts.paused;
        let on = ask.from.clone().unwrap_or_else(|| "this branch".into());
        let commit_note = if self.commit.message.read(cx).value().trim().is_empty() {
            format!("On {on}, with a message AI writes from them.")
        } else {
            format!("On {on}, with the message in the box.")
        };
        let options = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(option(
                ("switch-carry", 0usize),
                ask.carry == Carry::Along,
                "Bring them along",
                format!("They stay changed on {local}. Works when nothing clashes."),
                t,
                cx.listener(|this, _, _, cx| this.set_carry(Carry::Along, cx)),
            ))
            .child(option(
                ("switch-carry", 1usize),
                ask.carry == Carry::Aside,
                "Put them aside (stash)",
                "Get them back later from Branches.".into(),
                t,
                cx.listener(|this, _, _, cx| this.set_carry(Carry::Aside, cx)),
            ))
            .child(option(
                ("switch-carry", 2usize),
                ask.carry == Carry::Commit,
                "Commit them first",
                commit_note,
                t,
                cx.listener(|this, _, _, cx| this.set_carry(Carry::Commit, cx)),
            ));
        let body = div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .pt(px(18.))
            .px(px(20.))
            .pb(px(20.))
            .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(uncommitted_words(&ask.files)))
            .child(options)
            .when(agents > 0, |this| {
                this.child(
                    div().flex().items_center().gap(px(7.)).child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_muted)).child(
                        div().text_size(px(12.)).text_color(t.text_muted).child(if agents == 1 {
                            "1 agent keeps working on its own branch either way.".to_owned()
                        } else {
                            format!("{agents} agents keep working on their own branches either way.")
                        }),
                    ),
                )
            });
        let foot = foot(t)
            .child(div().flex_1())
            .child(Btn::new("switch-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| this.close_ask(cx))))
            .child(Btn::new("switch-go", "Switch").primary().on_click(cx.listener(|this, _, window, cx| {
                if let Some(Ask::Switch(ask)) = this.side.work.ask.take() {
                    this.switch_carrying(ask, window, cx);
                }
            })));
        dialog(480., t).child(head(IconName::GitBranch, 14., format!("Switch to {local}?"), None, t, cx)).child(body).child(foot)
    }

    fn set_carry(&mut self, carry: Carry, cx: &mut Context<Self>) {
        if let Some(Ask::Switch(ask)) = &mut self.side.work.ask {
            ask.carry = carry;
        }
        cx.notify();
    }

    fn render_pull_ask(&self, ask: &PullAsk, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let recommended = |mode: PullMode| if (mode == PullMode::Rebase) == ask.diverged.clean { " Recommended here." } else { "" };
        let ours = if ask.diverged.ours == 1 { "my commit".to_owned() } else { format!("my {} commits", ask.diverged.ours) };
        let options = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(option(
                ("pull-mode", 0usize),
                ask.mode == PullMode::Rebase,
                &format!("Put {ours} on top (rebase)"),
                format!("Clean, straight history.{}", recommended(PullMode::Rebase)),
                t,
                cx.listener(|this, _, _, cx| this.set_pull_mode(PullMode::Rebase, cx)),
            ))
            .child(option(
                ("pull-mode", 1usize),
                ask.mode == PullMode::Merge,
                "Merge them together",
                format!("Keeps both lines of history, adds a merge commit.{}", recommended(PullMode::Merge)),
                t,
                cx.listener(|this, _, _, cx| this.set_pull_mode(PullMode::Merge, cx)),
            ));
        let body = div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .pt(px(18.))
            .px(px(20.))
            .pb(px(20.))
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(t.text_secondary)
                    .child(diverged_words(&ask.diverged, &ask.remote)),
            )
            .child(options);
        let always = ask.always;
        let foot = foot(t)
            .child(
                div()
                    .id("pull-always")
                    .control(accesskit::Role::CheckBox, "Always do this", t)
                    .aria_toggled(if always { accesskit::Toggled::True } else { accesskit::Toggled::False })
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(Ask::Pull(ask)) = &mut this.side.work.ask {
                            ask.always = !always;
                        }
                        cx.notify();
                    }))
                    .child(checkbox(always, t))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Always do this")),
            )
            .child(div().flex_1())
            .child(Btn::new("pull-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| this.close_ask(cx))))
            .child(Btn::new("pull-go", "Pull").primary().on_click(cx.listener(|this, _, window, cx| {
                if let Some(Ask::Pull(ask)) = this.side.work.ask.take() {
                    if ask.always {
                        // Settings › Git and GitHub › When pulling, and
                        // Ask when both sides moved off.
                        let value = if ask.mode == PullMode::Rebase { "rebase" } else { "merge" };
                        store::set("git.pull", &store::Scope::User, Some(serde_json::json!(value)), cx);
                        store::set("git.pull_ask", &store::Scope::User, Some(serde_json::json!(false)), cx);
                    }
                    this.pull_as(ask.mode, ask.push, window, cx);
                }
            })));
        dialog(480., t).child(head(IconName::ArrowDown, 12., format!("{} moved on", ask.branch), None, t, cx)).child(body).child(foot)
    }

    fn set_pull_mode(&mut self, mode: PullMode, cx: &mut Context<Self>) {
        if let Some(Ask::Pull(ask)) = &mut self.side.work.ask {
            ask.mode = mode;
        }
        cx.notify();
    }

    fn render_open_pr(&self, open: &OpenPr, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let label = |text: &'static str| div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(text);
        let sparkle = |id: &'static str| {
            div()
                .id(id)
                .control(accesskit::Role::Button, "Write it with AI", t)
                .flex_none()
                .cursor_pointer()
                .hover(|this| this.opacity(0.8))
                .on_click(cx.listener(|this, _, window, cx| this.write_pr_text(window, cx)))
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
        };
        let title = div().flex().flex_col().gap(px(6.)).child(label("Title")).child(
            crate::kit::field(t)
                .h(px(32.))
                .px(px(10.))
                .gap(px(7.))
                .rounded(px(7.))
                .child(div().flex_1().child(Input::new(&open.title).appearance(false).px_0().py_0().text_size(px(12.5))))
                .child(sparkle("open-pr-title-ai")),
        );
        let written = if open.writing {
            "Writing\u{2026}".to_owned()
        } else {
            match open.written_from {
                Some(1) => "Written from 1 commit \u{b7} Rewrite".to_owned(),
                Some(n) => format!("Written from {n} commits \u{b7} Rewrite"),
                None => "Write it".to_owned(),
            }
        };
        let description = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div().flex().items_center().child(label("Description")).child(div().flex_1()).child(
                    div()
                        .id("open-pr-rewrite")
                        .control(accesskit::Role::Button, "Rewrite with AI", t)
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .cursor_pointer()
                        .hover(|this| this.opacity(0.8))
                        .on_click(cx.listener(|this, _, window, cx| this.write_pr_text(window, cx)))
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                        .child(div().text_size(px(11.5)).text_color(t.purple).child(written)),
                ),
            )
            .child(
                crate::kit::field(t).flex_col().items_start().py(px(8.)).px(px(10.)).rounded(px(7.)).child(
                    div()
                        .w_full()
                        .text_color(t.text_secondary)
                        .line_height(px(17.))
                        .child(Textarea::new(&open.body).appearance(false).xsmall().text_size(px(12.))),
                ),
            );
        let mut reviewers =
            div().flex().items_center().gap(px(10.)).child(div().text_size(px(12.)).text_color(t.text_secondary).child("Reviewers"));
        for (ix, login) in open.reviewers.iter().enumerate() {
            let who = login.clone();
            reviewers = reviewers.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .py(px(2.))
                    .pl(px(8.))
                    .pr(px(6.))
                    .rounded(px(5.))
                    .bg(t.surface_active)
                    .child(div().text_size(px(11.5)).text_color(t.text).child(login.clone()))
                    .child(
                        div()
                            .id(("open-pr-reviewer-remove", ix))
                            .control(accesskit::Role::Button, "Remove this reviewer", t)
                            .cursor_pointer()
                            .hover(|this| this.opacity(0.7))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(Ask::Open(open)) = &mut this.side.work.ask {
                                    open.reviewers.retain(|login| *login != who);
                                }
                                cx.notify();
                            }))
                            .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted)),
                    ),
            );
        }
        let draft = open.draft;
        reviewers = reviewers
            .child(
                div()
                    .id("open-pr-reviewer-add")
                    .control(accesskit::Role::Button, "Add a reviewer", t)
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .py(px(2.))
                    .px(px(6.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| this.add_reviewer_menu(event.position(), cx)))
                    .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text))
                    .child(div().text_size(px(11.5)).text_color(t.text).child("Add")),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(toggle("open-pr-draft", draft, t, {
                        let page = cx.entity().downgrade();
                        move |on, _, cx| {
                            let _ = page.update(cx, |this, cx| {
                                if let Some(Ask::Open(open)) = &mut this.side.work.ask {
                                    open.draft = on;
                                }
                                cx.notify();
                            });
                        }
                    }))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Draft")),
            );
        let body =
            div().flex().flex_col().gap(px(12.)).pt(px(18.)).px(px(20.)).pb(px(20.)).child(title).child(description).child(reviewers);
        let prereview = open.prereview;
        let opening = open.opening;
        let foot = foot(t)
            .child(
                div()
                    .id("open-pr-prereview")
                    .control(accesskit::Role::CheckBox, "Pre-review with AI first", t)
                    .aria_toggled(if prereview { accesskit::Toggled::True } else { accesskit::Toggled::False })
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(Ask::Open(open)) = &mut this.side.work.ask {
                            open.prereview = !prereview;
                        }
                        cx.notify();
                    }))
                    .child(checkbox(prereview, t))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Pre-review with AI first")),
            )
            .child(div().flex_1())
            .child(Btn::new("open-pr-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| this.close_ask(cx))))
            .child(
                div()
                    .id("open-pr-go")
                    .control(accesskit::Role::Button, "Open the pull request", t)
                    .flex()
                    .flex_none()
                    .items_center()
                    .py(px(3.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.accent)
                    .when(opening, |this| this.opacity(0.6))
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .on_click(cx.listener(|this, _, window, cx| this.open_pr(window, cx)))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_accent).child(if opening {
                        "Opening\u{2026}"
                    } else {
                        "Open pull request"
                    })),
            );
        let route = format!("{} \u{2192} {}", open.head, open.base);
        dialog(540., t).child(head(IconName::GitPullRequest, 12., "Open a pull request".into(), Some(route), t, cx)).child(body).child(foot)
    }
}

/// The floating card a question is asked in.
fn dialog(width: f32, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .w(px(width))
        .rounded(px(14.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
        .overflow_hidden()
}

/// A question's title bar: its icon, words, the route in mono, and ×.
fn head(icon: IconName, size: f32, title: String, route: Option<String>, t: &Tokens, cx: &mut Context<ChangesPage>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .h(px(52.))
        .pl(px(18.))
        .pr(px(14.))
        .border_b_1()
        .border_color(t.border_subtle)
        .child(Icon::new(icon).size(px(size)).text_color(if icon == IconName::GitPullRequest { t.green } else { t.text_secondary }))
        .child(div().flex_none().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
        .when_some(route, |this, route| {
            this.child(
                div().min_w_0().truncate().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(route),
            )
        })
        .child(div().flex_1())
        .child(
            div()
                .id("changes-ask-close")
                .control(accesskit::Role::Button, "Close", t)
                .flex_none()
                .cursor_pointer()
                .hover(|this| this.opacity(0.8))
                .on_click(cx.listener(|this, _, _, cx| this.close_ask(cx)))
                .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted)),
        )
}

/// A question's foot, where its buttons sit.
fn foot(t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .pt(px(12.))
        .pb(px(12.))
        .pl(px(20.))
        .pr(px(16.))
        .border_t_1()
        .border_color(t.border_subtle)
}

/// One of a question's answers: a radio, its words and what it means.
fn option(
    id: impl Into<ElementId>,
    on: bool,
    title: &str,
    detail: String,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .control(accesskit::Role::RadioButton, title.to_string(), t)
        .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
        .flex()
        .items_center()
        .gap(px(10.))
        .py(px(9.))
        .px(px(11.))
        .rounded(px(8.))
        .when(on, |this| this.bg(with_alpha(t.blue, 0x14)).border(px(1.5)).border_color(t.blue))
        .when(!on, |this| this.border_1().border_color(t.border_default).hover(|this| this.bg(t.surface_subtle)))
        .cursor_pointer()
        .on_click(on_click)
        .child(
            div()
                .flex_none()
                .size(px(16.))
                .rounded_full()
                .when(on, |this| this.border(px(4.5)).border_color(t.blue))
                .when(!on, |this| this.border_1().border_color(t.border_strong)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title.to_owned()))
                .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(detail)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_stash_says_how_old_it_is() {
        assert_eq!(stash_age(10 * 60), "10 min ago");
        assert_eq!(stash_age(3 * 86_400), "3 days ago");
        assert_eq!(stash_age(9 * 86_400), "last week");
        assert_eq!(stash_age(40 * 86_400), "last month");
    }

    #[test]
    fn the_switch_names_what_isnt_committed() {
        let two = vec!["crates/dove-git/src/lib.rs".to_owned(), "crates/dove-git/Cargo.toml".to_owned()];
        assert_eq!(uncommitted_words(&two), "You have 2 changes that aren't committed: lib.rs and Cargo.toml.");
        assert_eq!(uncommitted_words(&two[..1]), "You have 1 change that isn't committed: lib.rs.");
    }

    #[test]
    fn the_pull_says_who_moved_and_whether_lines_meet() {
        let clean = Diverged { theirs: 3, ours: 2, clean: true };
        assert_eq!(
            diverged_words(&clean, "GitHub"),
            "GitHub has 3 commits you don't. You have 2 it doesn't. They don't touch the same lines."
        );
        let clash = Diverged { theirs: 1, ours: 1, clean: false };
        assert_eq!(
            diverged_words(&clash, "origin"),
            "origin has 1 commit you don't. You have 1 it doesn't. Some of the same lines changed on both sides."
        );
    }

    #[test]
    fn ai_answers_split_into_title_and_description() {
        let (title, body) = pr_text(
            "Title: Make the gutter debounce configurable.\n\nAdds gutter.debounce_ms (default 150) to settings.\nTests: 2 new, all 34 pass.\n",
        );
        assert_eq!(title, "Make the gutter debounce configurable");
        assert_eq!(body, "Adds gutter.debounce_ms (default 150) to settings.\nTests: 2 new, all 34 pass.");
        let (title, body) = pr_text("```\n# Fix flicker on save\nThe gutter no longer redraws twice.\n```");
        assert_eq!((title.as_str(), body.as_str()), ("Fix flicker on save", "The gutter no longer redraws twice."));
    }

    #[test]
    fn a_merge_says_when_by_the_calendar() {
        let at = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&chrono::Utc);
        // Saturday 5 December 2026, then the Monday after at 9:00.
        let now = at("2026-12-07T09:00:00Z");
        assert_eq!(merged_when(at("2026-12-07T07:00:00Z"), now, &chrono::Utc), "2h ago");
        assert_eq!(merged_when(at("2026-12-06T23:30:00Z"), now, &chrono::Utc), "yesterday");
        assert_eq!(merged_when(at("2026-12-05T12:00:00Z"), now, &chrono::Utc), "Sat");
        assert_eq!(merged_when(at("2026-11-12T18:24:59Z"), now, &chrono::Utc), "Nov 12");
    }
}
