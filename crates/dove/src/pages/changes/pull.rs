//! A pull request in the middle of the Changes view (frame "Dove IDE ·
//! Changes tab · a pull request with review comments", and the sheet's
//! "Draft a reply with AI", "Fix with agents, running" and "Merged").
//!
//! The Conversation: what is left to answer (Reply myself, or Fix with
//! agents, which runs the review through agents and waits for you before
//! anything is pushed), who asked for changes, each open review thread
//! with the code it is on, its comments, a reply box (Draft a reply writes
//! one with AI; nothing is posted until you send it) and Resolve; threads
//! already settled fold to a line; failing checks with their log and Ask
//! agents to fix; and the footer: what stands between it and a merge, how
//! to merge, Merge. Once merged: tidy the branch away and go back to the
//! base branch. Files and Checks list the PR's files and checks.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ChangesPage, Mode, ai,
    gitkit::{self, Mark},
    model,
    side::report,
};
use crate::kit::Control as _;
use crate::{
    github::{
        self, AskFlock, ReviewState,
        conversation::{self, CheckState, Conversation, MergeHow, PrState, Verdict},
    },
    kit::Btn,
    panes::file_icon,
    pr_flock::run::ReviewRun,
    theme::{Tokens, tokens, with_alpha},
};

/// The answer to a review comment, written by AI: what it tells the model.
const DRAFT_SYSTEM: &str = "You answer a code review comment on a pull request, as its author. Answer with the reply only: one to three plain sentences, friendly and specific, saying what you will change (or why not). No greeting, no sign-off, no quotes around it.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PullTab {
    #[default]
    Conversation,
    Files,
    Checks,
}

/// A reply AI is writing or wrote: the model's name, and whether it is
/// still writing.
#[derive(Clone)]
struct Drafted {
    model: SharedString,
    writing: bool,
}

/// What a merge just did, for the Merged card.
#[derive(Clone)]
struct Merged {
    how: MergeHow,
    /// Tasks whose commits it carried, moved to Done.
    tasks: Vec<SharedString>,
    at: i64,
}

pub struct PullView {
    pub number: u64,
    read: Option<Result<Arc<Conversation>, SharedString>>,
    reading: Option<Task<()>>,
    tab: PullTab,
    replies: HashMap<String, Entity<InputState>>,
    drafts: HashMap<String, Drafted>,
    expanded: HashSet<String>,
    how: MergeHow,
    merged: Option<Merged>,
    /// A thread being answered or resolved.
    sending: HashSet<String>,
    _subscriptions: Vec<Subscription>,
}

impl PullView {
    pub fn new(number: u64) -> Self {
        Self {
            number,
            read: None,
            reading: None,
            tab: PullTab::Conversation,
            replies: HashMap::new(),
            drafts: HashMap::new(),
            expanded: HashSet::new(),
            how: MergeHow::Squash,
            merged: None,
            sending: HashSet::new(),
            _subscriptions: Vec::new(),
        }
    }
}

impl ChangesPage {
    fn pull_view(&mut self) -> Option<&mut PullView> {
        match &mut self.mode {
            Mode::Pull(view) => Some(view),
            _ => None,
        }
    }

    /// Show pull request `number`'s Conversation in the middle.
    pub(super) fn open_pull(&mut self, number: u64, cx: &mut Context<Self>) {
        self.mode = Mode::Pull(PullView::new(number));
        self.read_pull(cx);
        if let Some(root) = self.root.clone() {
            cx.background_executor().spawn(async move { github::mark_seen(&root, number) }).detach();
        }
        cx.notify();
    }

    /// Read the open pull request again.
    pub(super) fn read_pull(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(number) = self.pull_view().map(|view| view.number) else { return };
        let job = cx.background_executor().spawn(async move { conversation::read(&root, number) });
        let task = cx.spawn(async move |this, cx| {
            let read = job.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(view) = this.pull_view().filter(|view| view.number == number) {
                    view.reading = None;
                    view.read = Some(read.map(Arc::new).map_err(|error| error.to_string().into()));
                }
                this.sync_pr_row(number);
                cx.notify();
            });
        });
        if let Some(view) = self.pull_view() {
            view.reading = Some(task);
        }
    }

    /// The pull request's row in the list says what its Conversation just
    /// read (a review that came in since the list was read).
    fn sync_pr_row(&mut self, number: u64) {
        let Some(Ok(pr)) = self.pull_view().and_then(|view| view.read.clone()) else { return };
        let super::side::Prs::Read(inbox) = &mut self.side.prs else { return };
        let stale = |row: &crate::github::PrSummary| row.number == number && (row.review != pr.review || row.draft != pr.draft);
        if !inbox.mine.iter().chain(&inbox.review_requested).chain(&inbox.merged).any(stale) {
            return;
        }
        let inbox = Arc::make_mut(inbox);
        for row in inbox.mine.iter_mut().chain(&mut inbox.review_requested).chain(&mut inbox.merged).filter(|row| row.number == number) {
            row.review = pr.review;
            row.draft = pr.draft;
        }
    }

    pub(super) fn render_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Mode::Pull(view) = &self.mode else { return div().into_any_element() };
        let read = view.read.clone();
        let tab = view.tab;
        let body = match &read {
            None => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(14.))
                .children((0..4usize).map(|ix| crate::kit::skeleton(("pull-skeleton", ix), relative(0.6).into(), 12., &t, cx)))
                .into_any_element(),
            Some(Err(error)) => div().p(px(14.)).text_size(px(12.5)).text_color(t.text_muted).child(error.clone()).into_any_element(),
            Some(Ok(pr)) => {
                self.ensure_reply_boxes(pr, window, cx);
                match tab {
                    PullTab::Conversation => self.render_conversation(pr, &t, cx),
                    PullTab::Files => self.render_pull_files(pr, &t, cx),
                    PullTab::Checks => self.render_pull_checks(pr, &t, cx),
                }
            }
        };
        let mut column = div().flex().flex_col().size_full().bg(t.panel_bg);
        if let Some(Ok(pr)) = &read {
            column = column.child(self.render_pull_header(pr, &t)).child(self.render_pull_sub(pr, tab, &t, cx));
        }
        column = column.child(div().id("pull-scroll").flex_1().min_h_0().overflow_y_scroll().child(body));
        if let (Some(Ok(pr)), PullTab::Conversation) = (&read, tab) {
            column = column.child(self.render_merge_footer(pr, &t, cx));
        }
        column.into_any_element()
    }

    /// A reply box for each open thread, made the first time it shows.
    fn ensure_reply_boxes(&mut self, pr: &Conversation, window: &mut Window, cx: &mut Context<Self>) {
        let missing: Vec<String> = match &self.mode {
            Mode::Pull(view) => {
                pr.open_threads().filter(|thread| !view.replies.contains_key(&thread.id)).map(|thread| thread.id.clone()).collect()
            }
            _ => return,
        };
        for id in missing {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Reply\u{2026}"));
            let thread = id.clone();
            let subscription = cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.send_reply(thread.clone(), window, cx);
                }
            });
            if let Some(view) = self.pull_view() {
                view.replies.insert(id, input);
                view._subscriptions.push(subscription);
            }
        }
    }

    fn render_pull_header(&self, pr: &Conversation, t: &Tokens) -> Div {
        let (words, color) = state_words(pr, t);
        let url = pr.url.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(44.))
            .px(px(14.))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(Icon::new(IconName::GitPullRequest).size(px(12.)).text_color(if pr.state == PrState::Merged {
                t.purple
            } else {
                t.green
            }))
            .child(
                div().min_w_0().truncate().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(pr.title.clone()),
            )
            .child(div().flex_none().text_size(px(12.5)).text_color(t.text_muted).child(format!("#{}", pr.number)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(18.))
                    .pl(px(7.))
                    .pr(px(8.))
                    .rounded(px(6.))
                    .bg(with_alpha(color, 0x24))
                    .child(div().size(px(6.)).rounded(px(3.)).bg(color))
                    .child(div().text_size(px(11.5)).text_color(color).child(words)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("pull-open-github")
                    .control(accesskit::Role::Link, "Open on GitHub", t)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.85))
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .child(div().text_size(px(12.)).text_color(t.blue).child("Open on GitHub"))
                    .child(Icon::new(IconName::ExternalLink).size(px(13.)).text_color(t.blue)),
            )
    }

    fn render_pull_sub(&self, pr: &Conversation, tab: PullTab, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let (passed, total) = pr.checks_passed();
        let labels: Vec<SharedString> = vec![
            "Conversation".into(),
            format!("Files {}", pr.changed_files).into(),
            if total == 0 { "Checks".into() } else { format!("Checks {passed} of {total}").into() },
        ];
        let picked = match tab {
            PullTab::Conversation => 0,
            PullTab::Files => 1,
            PullTab::Checks => 2,
        };
        let page = cx.weak_entity();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(40.))
            .px(px(14.))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(gitkit::seg("pull-tabs", &labels, picked, t, move |ix, _, cx| {
                let _ = page.update(cx, |this, cx| {
                    if let Some(view) = this.pull_view() {
                        view.tab = [PullTab::Conversation, PullTab::Files, PullTab::Checks][ix];
                    }
                    cx.notify();
                });
            }))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary))
                    .child(pr.head.clone())
                    .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_secondary))
                    .child(pr.base.clone()),
            )
    }

    fn render_conversation(&mut self, pr: &Arc<Conversation>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().flex().flex_col().gap(px(12.)).p(px(14.));
        if let Some(merged) = self.merged_card(pr, t, cx) {
            list = list.child(merged);
        }
        let open = pr.open_threads().count();
        if pr.state == PrState::Open {
            match ReviewRun::for_pr(pr.number, cx) {
                Some((session, run)) => list = list.child(self.render_fix_run(pr, session, run, t, cx)),
                None if open > 0 => list = list.child(self.render_answer_banner(pr, open, t, cx)),
                None => {}
            }
        }
        if let Some(review) = pr.changes_asked().or_else(|| pr.reviews.iter().find(|review| review.verdict == Verdict::Approved)) {
            let what = match review.verdict {
                Verdict::ChangesRequested => "asked for changes",
                Verdict::Approved => "approved",
                Verdict::Commented => "commented",
            };
            let when = review.submitted.map(|at| gitkit::long_ago(gitkit::now_unix() - at.timestamp())).unwrap_or_default();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(avatar(review.author == pr.login, t))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(who(&review.author, &pr.login)),
                    )
                    .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(format!("{what} {when}")))
                    .child(div().flex_1())
                    .when(!review.body.is_empty(), |this| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .child(format!("\u{201c}{}\u{201d}", review.body.lines().next().unwrap_or_default())),
                        )
                    }),
            );
        } else if pr.state == PrState::Open && pr.threads.is_empty() {
            let asked: Vec<&str> = pr.requested.iter().map(String::as_str).collect();
            let words = if asked.is_empty() {
                "Nobody has reviewed it yet.".to_owned()
            } else {
                format!("Nobody has reviewed it yet. Asked: {}.", and_list(&asked))
            };
            list = list.child(div().text_size(px(12.5)).text_color(t.text_muted).child(words));
        }
        let language_of = |path: &str| crate::panes::language_for(std::path::Path::new(path));
        for (ix, thread) in pr.threads.iter().enumerate() {
            let settled = thread.resolved || thread.outdated;
            let expanded = matches!(&self.mode, Mode::Pull(view) if view.expanded.contains(&thread.id));
            if settled && !expanded {
                list = list.child(self.folded_thread(ix, thread, &pr.login, t, cx));
                continue;
            }
            list = list.child(self.render_thread(ix, thread, &pr.login, language_of(&thread.path), t, cx));
        }
        if let Some(failed) = pr.checks.iter().find(|check| check.state == CheckState::Failed) {
            let passed: Vec<&str> =
                pr.checks.iter().filter(|check| check.state == CheckState::Passed).map(|check| check.name.as_str()).collect();
            let url = failed.url.clone();
            let name = failed.name.clone();
            let number = pr.number;
            let head = pr.head.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .py(px(10.))
                    .px(px(14.))
                    .rounded(px(10.))
                    .bg(with_alpha(t.red, 0x0d))
                    .border_1()
                    .border_color(with_alpha(t.red, 0x40))
                    .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(match &failed.title {
                        Some(title) => format!("{} failed: {title}", failed.name),
                        None => format!("{} failed", failed.name),
                    }))
                    .when(!passed.is_empty(), |this| this.child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(format!("{} passed", and_list(&passed)))))
                    .child(div().flex_1())
                    .when_some(url, |this, url| this.child(Btn::new("pull-see-log", "See log").outline().on_click(move |_, _, cx| cx.open_url(&url))))
                    .child(Btn::new("pull-fix-check", "Ask agents to fix").outline().on_click(cx.listener(move |this, _, window, cx| {
                        this.give(format!("The {name} check fails on pull request #{number} (branch {head}). Read its output (`gh pr checks {number}`, then the failing run's log), fix what it reports on {head}, and show me the change before anything is pushed."), window, cx);
                    }))),
            );
        }
        list.into_any_element()
    }

    /// "3 review comments to answer": Reply myself, or Fix with agents.
    fn render_answer_banner(&self, pr: &Conversation, open: usize, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let number = pr.number;
        let first = pr.open_threads().next().map(|thread| thread.id.clone());
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .py(px(10.))
            .px(px(12.))
            .rounded(px(10.))
            .bg(with_alpha(t.purple, 0x12))
            .border_1()
            .border_color(with_alpha(t.purple, 0x59))
            .child(Icon::new(IconName::GitFork).size(px(13.)).text_color(t.yellow))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(if open == 1 {
                        "1 review comment to answer".to_owned()
                    } else {
                        format!("{open} review comments to answer")
                    }))
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(t.text_muted)
                            .child("Fix PR comments makes the changes, replies to each comment, and asks you before pushing."),
                    ),
            )
            .child(Btn::new("pull-reply-myself", "Reply myself").outline().on_click(cx.listener(move |this, _, window, cx| {
                if let (Some(first), Some(view)) = (first.as_ref(), this.pull_view())
                    && let Some(input) = view.replies.get(first).cloned()
                {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
            })))
            .child(
                div()
                    .id("pull-fix-with-agents")
                    .control(accesskit::Role::Button, "Fix with agents", t)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .py(px(3.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .on_click(move |_, window, cx| window.dispatch_action(Box::new(AskFlock { number }), cx))
                    .child(Icon::new(IconName::Play).size(px(15.)).text_color(white()))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(white()).child("Fix with agents")),
            )
    }

    /// The review run's card: its steps, what it is at, and (once its
    /// fixes are ready) Push and reply.
    fn render_fix_run(
        &self,
        pr: &Conversation,
        session: Entity<crate::agents::AgentSession>,
        run: Entity<ReviewRun>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::pr_flock::jobs::JobState;
        let summary = crate::tasks::summarize(&session, cx);
        let run_read = run.read(cx);
        let jobs = run_read.jobs.clone();
        let held = run_read.held();
        let working = jobs.iter().any(|job| matches!(job.state, JobState::Queued | JobState::Working));
        let waiting = held && !working && jobs.iter().any(|job| job.state == JobState::Finishing);
        let pushing = !held && jobs.iter().any(|job| job.state == JobState::Finishing);
        let finished = !jobs.is_empty() && jobs.iter().all(|job| job.state.done());
        let failed = jobs.iter().filter(|job| matches!(job.state, JobState::Failed(_))).count();
        let pushed = jobs.len() - failed;
        let title = if finished && pushed == 0 {
            "Fix PR comments stopped"
        } else if finished {
            "Fix PR comments is done"
        } else if waiting {
            "Fix PR comments is waiting for you"
        } else {
            "Fix PR comments is running"
        };
        #[derive(Clone, Copy, PartialEq)]
        enum Step {
            Done,
            Now,
            Later,
        }
        let steps = [
            ("Reader", Step::Done),
            ("Fixer", if working { Step::Now } else { Step::Done }),
            (
                "Ask you",
                if waiting {
                    Step::Now
                } else if working {
                    Step::Later
                } else {
                    Step::Done
                },
            ),
            (
                "Push",
                if finished && pushed > 0 {
                    Step::Done
                } else if pushing {
                    Step::Now
                } else {
                    Step::Later
                },
            ),
        ];
        let chip = |label: &'static str, step: Step| {
            let mut chip = div()
                .flex()
                .items_center()
                .gap(px(4.))
                .py(px(2.))
                .pl(px(6.))
                .pr(px(7.))
                .rounded(px(5.))
                .bg(if step == Step::Now { with_alpha(t.blue, 0x24) } else { t.veil(0x0d) })
                .text_size(px(11.))
                .text_color(if step == Step::Later { t.text_muted } else { t.text });
            chip = match step {
                Step::Done => chip.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green)),
                Step::Now => chip.child(crate::kit::spinner(13., t.blue)),
                Step::Later => chip.child(div().size(px(6.)).rounded(px(3.)).bg(t.veil(0x30))),
            };
            chip.child(label)
        };
        let comments = pr.open_comments();
        let mut plan = div().flex().flex_col().gap(px(4.)).child(plan_line(
            Some(true),
            format!("Read {} and the threads' code", if comments == 1 { "1 comment".to_owned() } else { format!("{comments} comments") }),
            t,
        ));
        for job in &jobs {
            let words =
                job.thread.comments.first().map(|comment| comment.body.lines().next().unwrap_or_default().to_owned()).unwrap_or_default();
            let line = match &job.state {
                JobState::Queued => format!("Next: {}", job.thread.path),
                JobState::Working => format!("{}: {words}", job.thread.path),
                JobState::Finishing if held => format!("Ready: {}", job.thread.path),
                JobState::Finishing => format!("Pushing the fix for {}", job.thread.path),
                JobState::Pushed { sha, reply, .. } => pushed_line(sha, reply),
                JobState::Failed(reason) => reason.clone(),
            };
            let mark = match &job.state {
                JobState::Failed(_) => None,
                state => Some(state.done() || (*state == JobState::Finishing && held)),
            };
            plan = plan.child(plan_line(mark, line, t));
        }
        let open = session.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .py(px(12.))
            .px(px(14.))
            .rounded(px(10.))
            .bg(with_alpha(t.purple, 0x0f))
            .border_1()
            .border_color(with_alpha(t.purple, 0x59))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(Icon::new(IconName::GitFork).size(px(13.)).text_color(t.yellow))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(crate::tasks::spent(summary.started.elapsed(), summary.cost)),
                    )
                    .child(
                        Btn::new("pull-run-open", "Open task")
                            .outline()
                            .on_click(move |_, window, cx| crate::pages::agents::open_task(open.clone(), window, cx)),
                    ),
            )
            .child(div().flex().flex_wrap().items_center().gap(px(4.)).children(steps.into_iter().map(|(label, step)| chip(label, step))))
            .child(plan)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).child(match (finished, pushed, failed) {
                        (true, _, 0) => "Its fixes are pushed and every comment has its reply.".to_owned(),
                        (true, 0, _) => "Nothing was pushed: these threads are yours to answer.".to_owned(),
                        (true, pushed, failed) => format!("{pushed} pushed with their replies; {failed} left for you to answer."),
                        _ => "It will show you the changes and its replies before anything is pushed.".to_owned(),
                    }))
                    .when(waiting, |this| {
                        this.child(Btn::new("pull-run-push", "Push and reply").primary().on_click(cx.listener(move |this, _, _, cx| {
                            run.update(cx, |run, cx| run.approve(cx));
                            this.read_pull(cx);
                        })))
                    }),
            )
    }

    fn folded_thread(&self, ix: usize, thread: &conversation::Thread, login: &str, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = thread.id.clone();
        let first = thread.comments.first();
        let words = first
            .map(|comment| format!("{}: \u{201c}{}\u{201d}", who(&comment.author, login), comment.body.lines().next().unwrap_or_default()))
            .unwrap_or_default();
        let count = thread.comments.len();
        div()
            .id(("pull-folded", ix))
            .control(accesskit::Role::Button, format!("{}: {words}. Show the thread", thread.path), t)
            .aria_expanded(false)
            .flex()
            .items_center()
            .gap(px(8.))
            .py(px(10.))
            .px(px(14.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x12))
            .cursor_pointer()
            .hover(|this| this.bg(t.veil(0x14)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(view) = this.pull_view() {
                    view.expanded.insert(id.clone());
                }
                cx.notify();
            }))
            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child(thread.path.clone()),
            )
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(words))
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(if count == 1 {
                "1 comment".to_owned()
            } else {
                format!("{count} comments")
            }))
    }

    fn render_thread(
        &self,
        ix: usize,
        thread: &conversation::Thread,
        login: &str,
        language: &str,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let rows = conversation::snippet(&thread.hunk, 2);
        let texts: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
        let highlighted = gitkit::highlighted(&texts, language, cx);
        let last = rows.len().saturating_sub(1);
        let path = thread.path.clone();
        let line = thread.line.or(thread.original_line).unwrap_or(1);
        let mut snippet =
            div().flex().flex_col().rounded(px(7.)).bg(t.panel_bg).border_1().border_color(t.veil(0x12)).overflow_hidden().child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(10.))
                    .bg(t.veil(0x08))
                    .border_b_1()
                    .border_color(t.veil(0x0f))
                    .child(file_icon(std::path::Path::new(&thread.path), t.text_secondary, t).size(px(14.)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(thread.path.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id(("pull-open-code", ix))
                            .control(accesskit::Role::Button, "Open in Code", t)
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(t.blue)
                            .cursor_pointer()
                            .hover(|this| this.opacity(0.85))
                            .on_click(cx.listener(move |this, _, window, cx| this.open_in_code(path.clone(), line, window, cx)))
                            .child("Open in Code"),
                    ),
            );
        for (row, ((number, _), (text, highlights))) in rows.iter().zip(highlighted).enumerate() {
            snippet =
                snippet.child(gitkit::code_row(*number, text, highlights, if row == last { Mark::Commented } else { Mark::Plain }, t));
        }
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .py(px(12.))
            .px(px(14.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x12))
            .child(snippet);
        let now = gitkit::now_unix();
        for comment in &thread.comments {
            let mine = comment.author == login;
            card = card.child(
                div().flex().gap(px(10.)).child(avatar(mine, t)).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(who(&comment.author, login)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(t.text_muted)
                                        .child(gitkit::tiny_age(now - comment.created.timestamp())),
                                )
                                .when(mine, |this| this.child(div().text_size(px(11.)).text_color(t.text_muted).child("you"))),
                        )
                        .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(comment.body.clone())),
                ),
            );
        }
        if thread.resolved {
            return card;
        }
        let Mode::Pull(view) = &self.mode else { return card };
        let Some(input) = view.replies.get(&thread.id).cloned() else { return card };
        let drafted = view.drafts.get(&thread.id).cloned();
        let sending = view.sending.contains(&thread.id);
        let (draft_id, resolve_id, send_id, discard_id, rewrite_id) =
            (thread.id.clone(), thread.id.clone(), thread.id.clone(), thread.id.clone(), thread.id.clone());
        match drafted {
            Some(drafted) => card
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .py(px(8.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .bg(t.input_bg)
                        .border(px(1.5))
                        .border_color(t.purple)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                                .child(div().text_size(px(11.)).text_color(t.purple).child(if drafted.writing {
                                    "Drafting\u{2026}".to_owned()
                                } else {
                                    format!("Draft \u{b7} {}", drafted.model)
                                })),
                        )
                        .child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(12.5))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            Btn::new(("pull-rewrite", ix), "Rewrite")
                                .outline()
                                .disabled(drafted.writing)
                                .on_click(cx.listener(move |this, _, window, cx| this.draft_reply(rewrite_id.clone(), window, cx))),
                        )
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Edit it right in the box"))
                        .child(div().flex_1())
                        .child(Btn::new(("pull-discard", ix), "Discard").outline().on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(view) = this.pull_view() {
                                view.drafts.remove(&discard_id);
                                if let Some(input) = view.replies.get(&discard_id).cloned() {
                                    input.update(cx, |input, cx| input.set_value("", window, cx));
                                }
                            }
                            cx.notify();
                        })))
                        .child(
                            Btn::new(("pull-send", ix), "Send reply")
                                .primary()
                                .disabled(drafted.writing || sending)
                                .on_click(cx.listener(move |this, _, window, cx| this.send_reply(send_id.clone(), window, cx))),
                        ),
                ),
            None => card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(px(7.))
                            .bg(t.input_bg)
                            .border_1()
                            .border_color(t.veil(0x1a))
                            .child(div().flex_1().child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(12.5))))
                            .child(
                                div()
                                    .id(("pull-draft", ix))
                                    .control(accesskit::Role::Button, "Draft a reply with AI", t)
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(px(4.))
                                    .cursor_pointer()
                                    .hover(|this| this.opacity(0.85))
                                    .on_click(cx.listener(move |this, _, window, cx| this.draft_reply(draft_id.clone(), window, cx)))
                                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                                    .child(div().text_size(px(11.5)).text_color(t.purple).child("Draft a reply")),
                            ),
                    )
                    .child(
                        Btn::new(("pull-resolve", ix), "Resolve")
                            .outline()
                            .disabled(sending)
                            .on_click(cx.listener(move |this, _, window, cx| this.resolve_thread(resolve_id.clone(), window, cx))),
                    ),
            ),
        }
    }

    fn open_in_code(&mut self, path: String, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            window.dispatch_action(Box::new(crate::actions::ShowCodeView), cx);
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(root.join(&path), line, 1, window, cx));
        });
    }

    /// Draft a reply to thread `id` with AI, into its box.
    fn draft_reply(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(pr)) = self.pull_view().and_then(|view| view.read.clone()) else { return };
        let Some(thread) = pr.threads.iter().find(|thread| thread.id == id) else { return };
        let hunk = if crate::ai::never_send(None, std::path::Path::new(&thread.path)) { crate::ai::LEFT_OUT } else { thread.hunk.as_str() };
        let mut prompt =
            format!("Pull request: {}\nFile: {}\n\nThe code the comment is on:\n{}\n\nThe thread:\n", pr.title, thread.path, hunk);
        for comment in &thread.comments {
            prompt.push_str(&format!("{}: {}\n", comment.author, comment.body));
        }
        if let Some(view) = self.pull_view() {
            view.drafts.insert(id.clone(), Drafted { model: "".into(), writing: true });
        }
        let job = cx.background_executor().spawn(async move {
            let mut model = String::new();
            let answer = dove_agents::native::complete_streaming(ai::ROLE, DRAFT_SYSTEM, &prompt, |streamed| {
                if let dove_agents::native::Streamed::Model(name) = streamed {
                    model = name.to_owned();
                }
                true
            });
            answer.map(|answer| (model, answer.trim().trim_matches('"').to_owned()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let drafted = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(view) = this.pull_view() else { return };
                match drafted {
                    Ok((model, answer)) => {
                        view.drafts.insert(id.clone(), Drafted { model: model.into(), writing: false });
                        if let Some(input) = view.replies.get(&id).cloned() {
                            input.update(cx, |input, cx| {
                                input.set_value(answer, window, cx);
                                input.focus(window, cx);
                            });
                        }
                    }
                    Err(error) => {
                        view.drafts.remove(&id);
                        Self::fail(window, cx, format!("The reply couldn't be drafted: {error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Post the reply in thread `id`'s box.
    fn send_reply(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(view) = self.pull_view() else { return };
        let Some(input) = view.replies.get(&id).cloned() else { return };
        let body = input.read(cx).value().trim().to_string();
        if body.is_empty() || !view.sending.insert(id.clone()) {
            return;
        }
        let thread = id.clone();
        let job = cx.background_executor().spawn(async move { github::reply(&root, &thread, &body) });
        cx.spawn_in(window, async move |this, cx| {
            let sent = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(view) = this.pull_view() {
                    view.sending.remove(&id);
                    if sent.is_ok() {
                        view.drafts.remove(&id);
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                }
                match sent {
                    Ok(_) => this.read_pull(cx),
                    Err(error) => Self::fail(window, cx, error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn resolve_thread(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(view) = self.pull_view() else { return };
        if !view.sending.insert(id.clone()) {
            return;
        }
        let thread = id.clone();
        let job = cx.background_executor().spawn(async move { github::set_resolved(&root, &thread, true) });
        cx.spawn_in(window, async move |this, cx| {
            let done = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(view) = this.pull_view() {
                    view.sending.remove(&id);
                }
                match done {
                    Ok(()) => this.read_pull(cx),
                    Err(error) => Self::fail(window, cx, error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_merge_footer(&self, pr: &Conversation, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let how = match &self.mode {
            Mode::Pull(view) => view.how,
            _ => MergeHow::Squash,
        };
        let blockers = pr.blockers();
        let (title, detail) = match (pr.state, &blockers) {
            (PrState::Merged, _) => ("Merged".to_owned(), format!("into {}", pr.base)),
            (PrState::Closed, _) => ("Closed".to_owned(), "Not merged".to_owned()),
            (_, Some(blockers)) => ("Can't merge yet".to_owned(), blockers.clone()),
            (_, None) => ("Ready to merge".to_owned(), format!("Into {}", pr.base)),
        };
        let can = pr.state == PrState::Open && blockers.is_none();
        let page = cx.weak_entity();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(56.))
            .px(px(14.))
            .border_t_1()
            .border_color(t.veil(0x12))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_w_0()
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                    .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail)),
            )
            .child(div().flex_1())
            .when(pr.state == PrState::Open, |this| {
                this.child(gitkit::seg(
                    "pull-merge-how",
                    &["Squash".into(), "Merge".into(), "Rebase".into()],
                    match how {
                        MergeHow::Squash => 0,
                        MergeHow::Merge => 1,
                        MergeHow::Rebase => 2,
                    },
                    t,
                    move |ix, _, cx| {
                        let _ = page.update(cx, |this, cx| {
                            if let Some(view) = this.pull_view() {
                                view.how = [MergeHow::Squash, MergeHow::Merge, MergeHow::Rebase][ix];
                            }
                            cx.notify();
                        });
                    },
                ))
                .child(
                    div()
                        .id("pull-merge")
                        .control(accesskit::Role::Button, "Merge", t)
                        .flex()
                        .flex_none()
                        .items_center()
                        .py(px(5.))
                        .px(px(12.))
                        .rounded(px(7.))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(!can, |this| this.bg(t.veil(0x14)).text_color(t.text).opacity(0.5))
                        .when(can, |this| {
                            this.bg(t.primary)
                                .text_color(t.on_primary)
                                .cursor_pointer()
                                .hover(|this| this.opacity(0.9))
                                .on_click(cx.listener(|this, _, window, cx| this.merge_pull(window, cx)))
                        })
                        .child("Merge"),
                )
            })
    }

    /// Merge on GitHub; the tasks whose commits it carried move to Done.
    fn merge_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(pr)) = self.pull_view().and_then(|view| view.read.clone()) else { return };
        let how = self.pull_view().map_or_else(MergeHow::default, |view| view.how);
        let number = pr.number;
        let (base, head) = (pr.base.clone(), pr.head.clone());
        self.run_git(
            "Merging",
            move |root| {
                let ids = dove_git::branchwork::commits_between(&root, &base, &head);
                let tasks: Vec<String> = dove_git::sync::tasks(&root, &ids).unwrap_or_default().into_values().flatten().collect();
                conversation::merge(&root, number, how).map_err(|error| anyhow::anyhow!("{error}"))?;
                Ok(tasks)
            },
            move |this, result, window, cx| match result {
                Ok(titles) => {
                    let mut moved: Vec<SharedString> = Vec::new();
                    for task in crate::tasks::tasks(cx) {
                        if titles.iter().any(|title| title.as_str() == task.title.as_ref()) && !moved.contains(&task.title) {
                            crate::tasks::mark_reviewed(&task.session, cx);
                            moved.push(task.title.clone());
                        }
                    }
                    if let Some(view) = this.pull_view() {
                        view.merged = Some(Merged { how, tasks: moved, at: gitkit::now_unix() });
                    }
                    this.read_pull(cx);
                    this.side.prs = super::side::Prs::NotRead;
                }
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }

    /// "Merged into main": tidy the branch away, back to the base.
    fn merged_card(&self, pr: &Conversation, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        if pr.state != PrState::Merged {
            return None;
        }
        let merged = match &self.mode {
            Mode::Pull(view) => view.merged.clone(),
            _ => None,
        };
        let how = merged.as_ref().map_or(MergeHow::Merge, |merged| merged.how);
        let when = merged
            .as_ref()
            .map(|merged| merged.at)
            .or(pr.merged_at.map(|at| at.timestamp()))
            .map(|at| gitkit::long_ago(gitkit::now_unix() - at))
            .unwrap_or_default();
        let short = pr.merge_commit.as_deref().map(|id| id[..id.len().min(7)].to_owned());
        let detail = match (how, short) {
            (MergeHow::Squash, Some(short)) => format!("squashed as {short} \u{b7} {when}"),
            (MergeHow::Rebase, _) => format!("rebased \u{b7} {when}"),
            (_, Some(short)) => format!("as {short} \u{b7} {when}"),
            (_, None) => when,
        };
        let current = self.deps.project.read(cx).git().map(|git| git.branch.name.clone());
        let (head, base, delete_head, switch_base) = (pr.head.clone(), pr.base.clone(), pr.head.clone(), pr.base.clone());
        let on_base = current.as_deref() == Some(base.as_str());
        // A fork's branch of the same name is not yours to delete.
        let local = !pr.fork
            && self
                .side
                .branches
                .as_ref()
                .and_then(|branches| branches.as_ref().ok())
                .is_none_or(|branches| branches.local.iter().any(|branch| branch.name == head));
        let merged_tip = pr.head_oid.clone();
        let tasks = merged.map(|merged| merged.tasks).unwrap_or_default();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .py(px(14.))
                .px(px(16.))
                .rounded(px(10.))
                .bg(with_alpha(t.purple, 0x0f))
                .border_1()
                .border_color(with_alpha(t.purple, 0x59))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(Icon::new(IconName::GitPullRequest).size(px(12.)).text_color(t.purple))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(format!("Merged into {base}")),
                        )
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(detail)),
                )
                .when(local || !on_base, |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Tidy up:"))
                            .when(local, |this| {
                                this.child(Btn::new("pull-delete-branch", format!("Delete {head}")).outline().on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        let (head, base, merged_tip) = (delete_head.clone(), switch_base.clone(), merged_tip.clone());
                                        this.side.branches = None;
                                        this.run_git(
                                            "Deleting the branch",
                                            move |root| {
                                                if current_branch(&root).as_deref() == Some(head.as_str()) {
                                                    dove_git::sync::switch(&root, &base, false)?;
                                                }
                                                // Squashed or rebased, its commits are in the base only as
                                                // new ones: GitHub's head commit says what was merged.
                                                if merged_tip.is_empty() {
                                                    dove_git::sync::delete_branch(&root, &head)
                                                } else {
                                                    dove_git::sync::delete_merged_branch(&root, &head, &merged_tip)
                                                }
                                            },
                                            report,
                                            window,
                                            cx,
                                        )
                                    },
                                )))
                            })
                            .when(!on_base, |this| {
                                this.child(Btn::new("pull-switch-base", format!("Switch to {base} and pull")).primary().on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.ask_switch(base.clone(), false, true, window, cx);
                                    }),
                                ))
                            }),
                    )
                })
                .children(tasks.into_iter().map(|task| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_muted))
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("Task {task} moved to Done.")))
                })),
        )
    }

    fn render_pull_files(&self, pr: &Conversation, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let number = pr.number;
        let mut list = div().flex().flex_col().py(px(8.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(14.))
                .pb(px(8.))
                .child(div().flex_1().text_size(px(12.)).text_color(t.text_muted).child(format!(
                    "{} \u{b7} +{} \u{2212}{}",
                    model::files(pr.changed_files as usize),
                    pr.additions,
                    pr.deletions
                )))
                .child(
                    Btn::new("pull-open-diff", "Open the diff")
                        .outline()
                        .on_click(cx.listener(move |this, _, window, cx| this.open_pr_diff(number, window, cx))),
                ),
        );
        for (ix, file) in pr.files.iter().enumerate() {
            let (name, folder) = model::name_and_folder(&file.path);
            list = list.child(
                div()
                    .id(("pull-file", ix))
                    .control(accesskit::Role::Button, file.path.clone(), t)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(7.))
                    .px(px(14.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x08)))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_pr_diff(number, window, cx)))
                    .child(file_icon(std::path::Path::new(&file.path), t.text_secondary, t).size(px(14.)))
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(name))
                    .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(folder))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.green).child(format!("+{}", file.additions)))
                    .child(div().text_size(px(11.5)).text_color(t.red).child(format!("\u{2212}{}", file.deletions))),
            );
        }
        list.into_any_element()
    }

    fn render_pull_checks(&self, pr: &Conversation, t: &Tokens, _: &mut Context<Self>) -> AnyElement {
        if pr.checks.is_empty() {
            return div()
                .p(px(14.))
                .text_size(px(12.5))
                .text_color(t.text_muted)
                .child("No checks ran on this pull request.")
                .into_any_element();
        }
        let mut list = div().flex().flex_col().py(px(8.));
        for (ix, check) in pr.checks.iter().enumerate() {
            let (icon, color) = match check.state {
                CheckState::Passed => (IconName::Check, t.green),
                CheckState::Failed => (IconName::X, t.red),
                CheckState::Pending => (IconName::LoaderCircle, t.yellow),
                CheckState::Skipped => (IconName::Minus, t.text_muted),
            };
            let url = check.url.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(7.))
                    .px(px(14.))
                    .child(crate::kit::icon_or_spinner(icon, 14., color))
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(check.name.clone()))
                    .children(
                        check
                            .title
                            .clone()
                            .map(|title| div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(title)),
                    )
                    .child(div().flex_1())
                    .when_some(url, |this, url| {
                        this.child(
                            div()
                                .id(("pull-check-log", ix))
                                .control(accesskit::Role::Link, "See log", t)
                                .text_size(px(11.5))
                                .text_color(t.blue)
                                .cursor_pointer()
                                .on_click(move |_, _, cx| cx.open_url(&url))
                                .child("See log"),
                        )
                    }),
            );
        }
        list.into_any_element()
    }
}

fn current_branch(root: &std::path::Path) -> Option<String> {
    dove_git::read_state(root).ok().map(|state| state.branch.name)
}

/// "Changes requested" in yellow, "Approved" in green…
fn state_words(pr: &Conversation, t: &Tokens) -> (&'static str, Hsla) {
    match (pr.state, pr.review) {
        (PrState::Merged, _) => ("Merged", t.purple),
        (PrState::Closed, _) => ("Closed", t.red),
        (_, _) if pr.draft => ("Draft", t.text_muted),
        (_, ReviewState::ChangesRequested) => ("Changes requested", t.yellow),
        (_, ReviewState::Approved) => ("Approved", t.green),
        _ => ("Waiting for review", t.text_secondary),
    }
}

/// "you" for the signed-in user, else the login.
fn who(author: &str, login: &str) -> String {
    if author == login { "you".to_owned() } else { author.to_owned() }
}

/// A commenter's square: GitHub's mark on a teal tint (yours blue).
fn avatar(mine: bool, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(6.))
        .bg(with_alpha(if mine { t.blue } else { t.teal }, 0x40))
        .child(Icon::new(IconName::Github).size(px(14.)).text_color(t.text))
}

/// A line of the run's plan: done (a tick), under way (`Some(false)`, a
/// spinner) or given up (`None`, a cross).
fn plan_line(done: Option<bool>, words: String, t: &Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(7.))
        .child(match done {
            Some(true) => Icon::new(IconName::Check).size(px(14.)).text_color(t.green).into_any_element(),
            Some(false) => crate::kit::spinner(13., t.blue).into_any_element(),
            None => Icon::new(IconName::X).size(px(13.)).text_color(t.red).into_any_element(),
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .text_color(if done == Some(false) { t.text } else { t.text_secondary })
                .child(words),
        )
}

fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A pushed fix's line in the plan: whether its reply on the thread went
/// out too.
fn pushed_line(sha: &str, reply: &Result<String, String>) -> String {
    let short = &sha[..sha.len().min(7)];
    match reply {
        Ok(_) => format!("Pushed {short} and replied"),
        Err(error) => format!("Pushed {short}; reply failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn names_join_as_a_sentence() {
        assert_eq!(and_list(&["build", "tests", "fmt"]), "build, tests and fmt");
        assert_eq!(and_list(&["build"]), "build");
        assert_eq!(who("sam", "sam"), "you");
        assert_eq!(who("lena-k", "sam"), "lena-k");
    }

    #[test]
    fn a_pushed_fix_says_when_its_reply_failed() {
        assert_eq!(pushed_line("a91c2f4e5", &Ok("Done. a91c2f4".into())), "Pushed a91c2f4 and replied");
        assert_eq!(pushed_line("a91c2f4e5", &Err("HTTP 502".into())), "Pushed a91c2f4; reply failed: HTTP 502");
    }
}
