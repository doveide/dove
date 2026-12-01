//! The card pane beside the board (frame 9791, "Pane · KES-142"): one card
//! in full (title, who, labels, description, checklist), its branch's
//! commits, its checks, the agents on it, and the next step of the
//! workflow with buttons that take it.

use std::{rc::Rc, sync::Arc};

use dove_build::Job;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use super::{
    connect_github,
    gh::{Check, CheckState, GhStatus, PrState, ReviewDecision},
    git::{self, Commit},
    model::{self, Card, Column, Origin},
    store::{self, Board, FlowStore, Step},
    view::{avatar, check_color, check_icon, dot, label_chip, stage_color},
};
use crate::{
    actions::ShowProblems,
    agents::is_running,
    chrome::agent_stack::{agent_logo, session_color},
    panes::{HOVER_EASE, PaneDeps, Tool, Tools, build, ease, ease_id, mix, panel_state},
    project::NoticeLevel,
    theme::{Tokens, tokens},
    workspace::notify,
};

pub const CARD_PANEL_NAME: &str = "dove.flow.card";

/// Persisted state of the card pane: the card it shows.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CardState {
    #[serde(default)]
    pub key: Option<String>,
}

/// What the pane's buttons do.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Move(Column),
    /// Start an agent on the failing checks.
    FixWithAgent,
    /// Create the branch, then start an agent on the item.
    StartWithAgent,
    /// Start an agent on the item, on its branch as it is.
    AskAgent,
    /// Mark the draft PR ready for review.
    Ready,
    /// Install or sign in to the GitHub CLI, or publish the repository.
    Connect,
    OpenUrl(String),
    /// Name a branch for the uncommitted changes.
    BranchHere,
    RunCheck,
    Switch(String),
    DeleteBranch,
}

struct Button {
    action: Action,
    label: SharedString,
    icon: IconName,
}

/// "Next in this workflow": what to do with the card now.
struct Next {
    text: String,
    primary: Option<Button>,
    secondary: Option<Button>,
}

fn button(action: Action, label: impl Into<SharedString>, icon: IconName) -> Option<Button> {
    Some(Button {
        action,
        label: label.into(),
        icon,
    })
}

/// The next step for `card`, from where it is and how its checks stand.
fn next_step(card: &Card, board: &Board, checks: &[Check]) -> Next {
    let base = &board.local.default_branch;
    let current = board.local.current.as_deref();
    let failing: Vec<&Check> = checks.iter().filter(|check| check.state == CheckState::Fail).collect();
    let review_plan = store::plan(card, Column::Review, board);
    let review_text = |plan: &Result<store::Plan, String>| match plan {
        Ok(plan) => format!("Dove {}.", lower_first(&plan.detail)),
        Err(reason) => format!("{reason}."),
    };
    match card.column {
        Column::Backlog => {
            let plan = store::plan(card, Column::InProgress, board);
            Next {
                text: match &plan {
                    Ok(plan) => format!("Start it: Dove {}.", lower_first(&plan.detail)),
                    Err(reason) => format!("{reason}."),
                },
                primary: button(Action::StartWithAgent, "Start with agent", IconName::WandSparkles),
                secondary: button(Action::Move(Column::InProgress), "Move to In progress", IconName::GitBranch),
            }
        }
        Column::InProgress if card.origin == Origin::WorkingTree => Next {
            text: format!(
                "These changes are on {base}. Move them to a branch of their own to start the workflow; the changes come along."
            ),
            primary: button(Action::BranchHere, "Create branch", IconName::GitBranch),
            secondary: None,
        },
        Column::InProgress => {
            let branch = card.branch_name.clone().unwrap_or_default();
            let on_it = current == Some(branch.as_str());
            if !failing.is_empty() {
                let names = failing.iter().map(|check| check.name.as_str()).collect::<Vec<_>>().join(", ");
                return Next {
                    text: format!("Fix the failing {names}, then move to Review. {}", review_text(&review_plan)),
                    primary: button(Action::FixWithAgent, "Fix with agent", IconName::WandSparkles),
                    secondary: button(Action::Move(Column::Review), "Move to Review", IconName::GitPullRequest),
                };
            }
            if !on_it && card.branch.as_ref().is_some_and(|branch| branch.worktree.is_none()) {
                return Next {
                    text: format!("Switch to {branch} to keep working on it here."),
                    primary: button(Action::Switch(branch), "Switch branch", IconName::GitBranch),
                    secondary: button(Action::Move(Column::Review), "Move to Review", IconName::GitPullRequest),
                };
            }
            match &board.gh {
                GhStatus::Ready { repo: Some(_), .. } => Next {
                    text: format!("When it's ready, move it to Review. {}", review_text(&review_plan)),
                    primary: button(Action::Move(Column::Review), "Move to Review", IconName::GitPullRequest),
                    secondary: button(Action::AskAgent, "Continue with agent", IconName::WandSparkles),
                },
                status => {
                    let merge = store::plan(card, Column::Merged, board);
                    let connect = match status {
                        GhStatus::Missing => "Install the GitHub CLI",
                        GhStatus::SignedOut => "Connect GitHub",
                        GhStatus::Ready { .. } => "Publish the repository to GitHub",
                    };
                    Next {
                        text: match merge {
                            Ok(plan) => format!(
                                "{connect} to open a pull request, or merge it locally: Dove {}.",
                                lower_first(&plan.detail)
                            ),
                            Err(reason) => format!("{connect} to open a pull request. {reason}."),
                        },
                        primary: button(
                            Action::Connect,
                            match status {
                                GhStatus::Missing => "Install GitHub CLI",
                                GhStatus::SignedOut => "Connect GitHub",
                                GhStatus::Ready { .. } => "Publish to GitHub",
                            },
                            IconName::LogIn,
                        ),
                        secondary: button(Action::Move(Column::Merged), "Merge locally", IconName::GitMerge),
                    }
                }
            }
        }
        Column::Review => {
            let Some(pr) = &card.pr else {
                return Next {
                    text: "It has no pull request.".into(),
                    primary: None,
                    secondary: None,
                };
            };
            let open = button(Action::OpenUrl(pr.url.clone()), "Open on GitHub", IconName::ExternalLink);
            if !failing.is_empty() {
                let names = failing.iter().map(|check| check.name.as_str()).collect::<Vec<_>>().join(", ");
                return Next {
                    text: format!("{names} {} on #{}: fix, push, and CI runs again.", if failing.len() == 1 { "fails" } else { "fail" }, pr.number),
                    primary: button(Action::FixWithAgent, "Fix with agent", IconName::WandSparkles),
                    secondary: open,
                };
            }
            if pr.draft {
                return Next {
                    text: format!("#{} is a draft. Mark it ready to ask for review.", pr.number),
                    primary: button(Action::Ready, "Mark ready for review", IconName::GitPullRequest),
                    secondary: open,
                };
            }
            if pr.review == ReviewDecision::ChangesRequested {
                return Next {
                    text: format!("Changes were requested on #{}.", pr.number),
                    primary: button(Action::AskAgent, "Address with agent", IconName::WandSparkles),
                    secondary: open,
                };
            }
            let merge = store::plan(card, Column::Merged, board);
            Next {
                text: match &merge {
                    Ok(plan) if pr.review == ReviewDecision::Approved => {
                        format!("Approved. Merge it: Dove {}.", lower_first(&plan.detail))
                    }
                    Ok(plan) => format!("Waiting on review. Then merge: Dove {}.", lower_first(&plan.detail)),
                    Err(reason) => format!("{reason}."),
                },
                primary: button(Action::Move(Column::Merged), "Merge", IconName::GitMerge),
                secondary: open,
            }
        }
        Column::Merged => {
            let when = model::age(card.updated, chrono::Utc::now());
            let into = card.pr.as_ref().map_or(base.as_str(), |pr| pr.base.as_str());
            let text = match (&card.pr, card.done, when) {
                (Some(pr), _, Some(when)) if pr.state == PrState::Merged => format!("Merged into {into} {when} ago."),
                (_, true, Some(when)) => format!("Done {when} ago."),
                _ => "Done.".into(),
            };
            let leftover = card
                .branch
                .as_ref()
                .filter(|branch| current != Some(branch.name.as_str()))
                .is_some();
            Next {
                text: if leftover {
                    format!("{text} Its local branch is still here.")
                } else {
                    text
                },
                primary: if leftover {
                    button(Action::DeleteBranch, "Delete branch", IconName::Trash)
                } else {
                    None
                },
                secondary: card
                    .url
                    .clone()
                    .or_else(|| card.pr.as_ref().map(|pr| pr.url.clone()))
                    .and_then(|url| button(Action::OpenUrl(url), "Open on GitHub", IconName::ExternalLink)),
            }
        }
    }
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What an agent is asked for a card.
fn agent_prompt(card: &Card, checks: &[Check], fix: bool) -> String {
    let branch = card.branch_name.as_deref().unwrap_or("the current branch");
    let mut prompt = String::new();
    if fix {
        prompt.push_str(&format!(
            "On branch `{branch}` ({} {}), these checks fail:\n",
            card.id, card.title
        ));
        for check in checks.iter().filter(|check| check.state == CheckState::Fail) {
            match &check.detail {
                Some(detail) => prompt.push_str(&format!("- {}: {detail}\n", check.name)),
                None => prompt.push_str(&format!("- {}\n", check.name)),
            }
        }
        prompt.push_str("\nFind the cause, fix it, run the failing check again to confirm, and commit the fix.");
        return prompt;
    }
    prompt.push_str(&format!("Work on {}: {}\n", card.id, card.title));
    if !card.description.is_empty() {
        prompt.push_str(&format!("\n{}\n", card.description));
    }
    if !card.subtasks.is_empty() {
        prompt.push_str("\nChecklist:\n");
        for subtask in &card.subtasks {
            prompt.push_str(&format!("- [{}] {}\n", if subtask.done { "x" } else { " " }, subtask.text));
        }
    }
    if let Some(pr) = &card.pr {
        prompt.push_str(&format!("\nIts pull request is #{} ({}).", pr.number, pr.url));
    }
    prompt.push_str(&format!("\nYou're on branch `{branch}`. Commit as you go."));
    prompt
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKind {
    Reviewers,
    BranchName,
}

pub struct FlowCardPanel {
    deps: PaneDeps,
    store: Entity<FlowStore>,
    focus_handle: FocusHandle,
    tools: Tools,
    input: Option<(InputKind, Entity<InputState>, Subscription)>,
    hovered: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl FlowCardPanel {
    pub fn new(deps: PaneDeps, key: Option<String>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store::store(&deps.project, cx);
        if key.is_some() {
            store.update(cx, |store, cx| store.select(key, cx));
        }
        let release = store.downgrade();
        cx.on_release(move |_, cx| {
            let _ = release.update(cx, |store, cx| store.select(None, cx));
        })
        .detach();
        let link = store.clone();
        let tools: Tools = Rc::new([Tool {
            id: "flow-card-link",
            icon: IconName::Link,
            label: "Copy link",
            run: Box::new(move |window, cx| {
                let card = link.read(cx).selected_card();
                let text = card.and_then(|card| {
                    card.url
                        .clone()
                        .or_else(|| card.pr.as_ref().map(|pr| pr.url.clone()))
                        .or_else(|| card.branch_name.clone())
                });
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    notify(window, cx, NoticeLevel::Info, format!("Copied {text}"));
                }
            }),
        }]);
        Self {
            deps,
            store: store.clone(),
            focus_handle: cx.focus_handle(),
            tools,
            input: None,
            hovered: None,
            _subscriptions: vec![cx.observe(&store, |_, _, cx| cx.notify())],
        }
    }

    /// Copy link, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    /// The card's id ("#142"), for the tab and the flight bar's chip.
    pub fn label(&self, cx: &App) -> SharedString {
        self.store
            .read(cx)
            .selected_card()
            .map_or_else(|| SharedString::new_static("Card"), |card| card.id.clone().into())
    }

    fn card(&self, cx: &App) -> Option<(Card, Arc<Board>)> {
        let store = self.store.read(cx);
        let board = store.board()?.clone();
        let card = store.selected_card()?.clone();
        Some((card, board))
    }

    fn ask_agent(&self, prompt: String, window: &mut Window, cx: &mut App) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
        });
    }

    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some((card, board)) = self.card(cx) else { return };
        let checks = self.store.read(cx).checks(&card).to_vec();
        match action {
            Action::Move(column) => match store::plan(&card, column, &board) {
                Ok(plan) => self.store.update(cx, |store, cx| store.perform(&card, plan, window, cx)),
                Err(reason) => notify(window, cx, NoticeLevel::Info, reason),
            },
            Action::FixWithAgent => self.ask_agent(agent_prompt(&card, &checks, true), window, cx),
            Action::AskAgent => self.ask_agent(agent_prompt(&card, &checks, false), window, cx),
            Action::StartWithAgent => match store::plan(&card, Column::InProgress, &board) {
                Ok(plan) => {
                    let mut started = card.clone();
                    if let store::Step::StartBranch { name, .. } = &plan.step {
                        started.branch_name = Some(name.clone());
                    }
                    let prompt = agent_prompt(&started, &checks, false);
                    let workspace = self.deps.workspace.clone();
                    let then: store::Then = Box::new(move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
                    });
                    self.store
                        .update(cx, |store, cx| store.perform_then(&card, plan, then, window, cx));
                }
                Err(reason) => notify(window, cx, NoticeLevel::Info, reason),
            },
            Action::Ready => {
                if let Some(pr) = &card.pr {
                    let number = pr.number;
                    self.store.update(cx, |store, cx| {
                        store.run_step(
                            &card.key,
                            "Mark ready for review",
                            Step::Ready { number },
                            Some(format!("Marks #{number} ready for review on GitHub")),
                            window,
                            cx,
                        )
                    });
                }
            }
            Action::Connect => connect_github(&self.deps, &board.gh, window, cx),
            Action::OpenUrl(url) => cx.open_url(&url),
            Action::BranchHere => self.open_input(InputKind::BranchName, window, cx),
            Action::RunCheck => build::start(Job::Check, board.root.clone(), cx),
            Action::Switch(branch) => self.store.update(cx, |store, cx| {
                store.run_step(&card.key, "Switch branch", Step::SwitchBranch { branch }, None, window, cx)
            }),
            Action::DeleteBranch => {
                if let Some(branch) = &card.branch {
                    let force = branch.ahead > 0 && !branch.merged && card.pr.as_ref().is_none_or(|pr| pr.state != PrState::Merged);
                    let name = branch.name.clone();
                    self.store.update(cx, |store, cx| {
                        store.run_step(
                            &card.key,
                            "Delete branch",
                            Step::DeleteBranch {
                                branch: name.clone(),
                                force: true,
                            },
                            Some(if force {
                                format!("Deletes {name} and commits that are only on it")
                            } else {
                                format!("Deletes the local branch {name}; its work is merged")
                            }),
                            window,
                            cx,
                        )
                    });
                }
            }
        }
    }

    fn open_input(&mut self, kind: InputKind, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = match kind {
            InputKind::Reviewers => "GitHub logins, comma-separated",
            InputKind::BranchName => "Branch name",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        if kind == InputKind::BranchName
            && let Some((card, board)) = self.card(cx)
        {
            let stem = card
                .icon_file
                .as_deref()
                .and_then(|file| std::path::Path::new(file).file_stem())
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "changes".into());
            let name = board.workflow.branch_for(None, &stem);
            input.update(cx, |input, cx| input.set_value(name, window, cx));
        }
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.submit_input(window, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.input = Some((kind, input, subscription));
        cx.notify();
    }

    fn submit_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((kind, input, _)) = self.input.take() else { return };
        cx.notify();
        let value = input.read(cx).value().trim().to_string();
        let Some((card, _)) = self.card(cx) else { return };
        if value.is_empty() {
            return;
        }
        match kind {
            InputKind::Reviewers => {
                let Some(number) = card.pr.as_ref().map(|pr| pr.number) else { return };
                let reviewers: String = value.split([',', ' ']).filter(|login| !login.is_empty()).collect::<Vec<_>>().join(",");
                self.store.update(cx, |store, cx| {
                    store.run_step(
                        &card.key,
                        "Request review",
                        Step::RequestReview {
                            number,
                            reviewers: reviewers.clone(),
                        },
                        Some(format!("Asks {reviewers} to review #{number} on GitHub")),
                        window,
                        cx,
                    )
                });
            }
            InputKind::BranchName => {
                if !git::is_valid_branch_name(&value) {
                    notify(window, cx, NoticeLevel::Error, format!("“{value}” isn't a valid branch name"));
                    return;
                }
                self.store.update(cx, |store, cx| {
                    store.run_step(&card.key, "Create branch", Step::BranchHere { name: value }, None, window, cx)
                });
            }
        }
    }

    // Rendering.

    fn section(label: &'static str, right: Option<(SharedString, Hsla, bool)>, t: &Tokens) -> Div {
        h_flex()
            .w_full()
            .gap(px(6.))
            .pt(px(6.))
            .pb(px(2.))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_muted)
                    .child(label),
            )
            .child(div().flex_1())
            .when_some(right, |this, (text, color, mono)| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(mono, |this| this.font_family(t.mono_font.clone()))
                        .text_size(px(11.5))
                        .text_color(color)
                        .child(text),
                )
            })
    }

    fn render_commits(&self, card: &Card, board: &Board, commits: Option<Arc<Vec<Commit>>>, t: &Tokens) -> Vec<AnyElement> {
        let Some(commits) = commits else {
            return vec![
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child("Reading commits…")
                    .into_any_element(),
            ];
        };
        let limit = if card.branch.is_some() { 6 } else { 3 };
        if commits.is_empty() {
            return vec![
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(format!("No commits on it yet beyond {}", board.local.default_branch)))
                    .into_any_element(),
            ];
        }
        commits
            .iter()
            .take(limit)
            .enumerate()
            .map(|(ix, commit)| {
                let first = ix == 0;
                h_flex()
                    .w_full()
                    .h(px(24.))
                    .gap(px(9.))
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(10.))
                            .h_full()
                            .child(div().absolute().left(px(4.)).top_0().bottom_0().w(px(2.)).bg(t.border_strong))
                            .child(
                                div()
                                    .absolute()
                                    .left(px(1.))
                                    .top(px(8.))
                                    .size(px(8.))
                                    .rounded_full()
                                    .border(px(1.5))
                                    .border_color(if first { t.accent } else { t.text_secondary })
                                    .bg(if first { t.accent } else { t.panel_bg }),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .child(SharedString::from(commit.subject.clone())),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(SharedString::from(commit.short.clone())),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_checks(&self, card: &Card, board: &Board, checks: &[Check], t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let row = |id: SharedString| {
            h_flex()
                .id(id)
                .w_full()
                .h(px(30.))
                .px(px(10.))
                .gap(px(8.))
                .rounded(px(8.))
                .bg(t.raised_bg)
        };
        if checks.is_empty() {
            let on_branch = card.branch_name.as_deref() == board.local.current.as_deref();
            let detail: SharedString = if on_branch {
                "Run Check to see how the branch builds".into()
            } else {
                "Local checks run on the checked-out branch".into()
            };
            return vec![
                row("flow-check-none".into())
                    .child(Icon::new(IconName::CircleDashed).size(px(14.)).text_color(t.text_muted))
                    .child(div().text_size(px(12.5)).text_color(t.text).child("No checks yet"))
                    .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail))
                    .child(div().flex_1())
                    .when(on_branch, |this| {
                        this.child(
                            div()
                                .id("flow-check-run")
                                .flex_none()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.accent)
                                .hover(|style| style.text_color(t.text))
                                .child("Run Check")
                                .on_click(cx.listener(|this, _, window, cx| this.act(Action::RunCheck, window, cx))),
                        )
                    })
                    .into_any_element(),
            ];
        }
        checks
            .iter()
            .enumerate()
            .map(|(ix, check)| {
                let color = check_color(check.state, t);
                let action: Option<(&'static str, Option<String>)> = match (&check.url, check.state) {
                    (Some(url), _) => Some(("Details", Some(url.clone()))),
                    (None, CheckState::Fail) => Some(("Open problems", None)),
                    _ => None,
                };
                row(SharedString::from(format!("flow-check-{ix}")))
                    .child(Icon::new(check_icon(check.state)).size(px(14.)).text_color(color))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(200.))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .child(SharedString::from(check.name.clone())),
                    )
                    .children(check.detail.clone().map(|detail| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(SharedString::from(detail))
                    }))
                    .child(div().flex_1())
                    .when_some(action, |this, (label, url)| {
                        this.child(
                            div()
                                .id(SharedString::from(format!("flow-check-act-{ix}")))
                                .flex_none()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.accent)
                                .hover(|style| style.text_color(t.text))
                                .child(label)
                                .on_click(move |_, window, cx| match &url {
                                    Some(url) => cx.open_url(url),
                                    None => window.dispatch_action(Box::new(ShowProblems), cx),
                                }),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }

    fn render_next(&self, next: Next, busy: Option<SharedString>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let primary = next.primary.map(|button| {
            let action = button.action.clone();
            h_flex()
                .id("flow-next-primary")
                .flex_none()
                .gap(px(6.))
                .px(px(12.))
                .py(px(6.))
                .rounded(px(8.))
                .cursor_pointer()
                .bg(t.accent)
                .hover(|style| style.bg(t.accent.opacity(0.88)))
                .child(Icon::new(button.icon).size(px(13.)).text_color(t.on_primary))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.on_primary)
                        .child(button.label),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.act(action.clone(), window, cx)))
        });
        let secondary = next.secondary.map(|button| {
            let action = button.action.clone();
            h_flex()
                .id("flow-next-secondary")
                .flex_none()
                .gap(px(6.))
                .px(px(12.))
                .py(px(6.))
                .rounded(px(8.))
                .cursor_pointer()
                .bg(t.panel_bg)
                .border_1()
                .border_color(t.border_strong)
                .hover(|style| style.bg(t.hover_bg))
                .child(Icon::new(button.icon).size(px(13.)).text_color(t.text_secondary))
                .child(div().text_size(px(12.5)).text_color(t.text).child(button.label))
                .on_click(cx.listener(move |this, _, window, cx| this.act(action.clone(), window, cx)))
        });
        v_flex()
            .w_full()
            .flex_none()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .rounded(px(12.))
            .bg(t.accent_tint)
            .child(
                h_flex()
                    .gap(px(7.))
                    .child(Icon::new(IconName::Sparkles).size(px(14.)).text_color(t.accent))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.accent)
                            .child("Next in this workflow"),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(12.5))
                    .line_height(px(19.))
                    .text_color(t.text)
                    .child(SharedString::from(next.text)),
            )
            .map(|this| match busy {
                Some(busy) => this.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(t.accent)
                        .child(SharedString::from(format!("{busy}…"))),
                ),
                None if primary.is_some() || secondary.is_some() => {
                    this.child(h_flex().gap(px(8.)).children(primary).children(secondary))
                }
                None => this,
            })
    }
}

impl EventEmitter<PanelEvent> for FlowCardPanel {}

impl Focusable for FlowCardPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for FlowCardPanel {
    fn panel_name(&self) -> &'static str {
        CARD_PANEL_NAME
    }

    fn dump(&self, cx: &App) -> PanelState {
        let key = self.store.read(cx).selected().map(str::to_string);
        panel_state(CARD_PANEL_NAME, &CardState { key })
    }
}

impl Panel for FlowCardPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.label(cx))
    }

    /// The card's id and its stage as a pill.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let card = self.store.read(cx).selected_card().cloned();
        h_flex()
            .gap(px(8.))
            .map(|this| match card {
                Some(card) => {
                    let color = stage_color(card.column, &t);
                    this.child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(t.text_muted)
                            .child(SharedString::from(card.id.clone())),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(5.))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(20.))
                            .bg(color.opacity(0.133))
                            .child(dot(6., color))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(color)
                                    .child(card.column.label()),
                            ),
                    )
                }
                None => this.child("Card"),
            })
    }

    fn dropdown_menu(&mut self, mut menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let Some((card, board)) = self.card(cx) else { return menu };
        let weak = cx.weak_entity();
        let item = |label: SharedString, icon: IconName, action: Action| {
            let weak = weak.clone();
            PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                let _ = weak.update(cx, |this, cx| this.act(action.clone(), window, cx));
            })
        };
        let current = board.local.current.as_deref();
        if let Some(branch) = card.branch.as_ref().filter(|branch| current != Some(branch.name.as_str())) {
            menu = menu.item(item(
                format!("Switch to {}", branch.name).into(),
                IconName::GitBranch,
                Action::Switch(branch.name.clone()),
            ));
        }
        if let Some(pr) = card.pr.as_ref().filter(|pr| pr.state == PrState::Open) {
            if pr.draft {
                menu = menu.item(item("Mark ready for review".into(), IconName::GitPullRequest, Action::Ready));
            }
            let weak = weak.clone();
            menu = menu.item(PopupMenuItem::new("Request review…").icon(IconName::UserPlus).on_click(
                move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| this.open_input(InputKind::Reviewers, window, cx));
                },
            ));
        }
        if let Some(url) = card.url.clone().or_else(|| card.pr.as_ref().map(|pr| pr.url.clone())) {
            menu = menu.item(item("Open on GitHub".into(), IconName::ExternalLink, Action::OpenUrl(url)));
        }
        if let Some(branch) = card.branch_name.clone() {
            menu = menu.item(PopupMenuItem::new("Copy branch name").icon(IconName::Copy).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(branch.clone()));
            }));
        }
        if card.column != Column::Merged
            && card.branch.as_ref().is_some_and(|branch| current != Some(branch.name.as_str()))
            && card.pr.as_ref().is_none_or(|pr| pr.state != PrState::Open)
        {
            menu = menu.separator().item(item("Delete branch…".into(), IconName::Trash, Action::DeleteBranch));
        }
        let store = self.store.clone();
        menu.separator().item(
            PopupMenuItem::new("Refresh board")
                .icon(IconName::RefreshCw)
                .on_click(move |_, _, cx| store.update(cx, |store, cx| store.refresh(cx))),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for FlowCardPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root = v_flex().id("flow-card").track_focus(&self.focus_handle).size_full();
        let Some((card, board)) = self.card(cx) else {
            let loading = self.store.read(cx).is_loading();
            return root
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(Icon::new(IconName::Workflow).size(px(22.)).text_color(t.text_muted))
                .child(
                    div()
                        .text_size(t.row_size)
                        .text_color(t.text_secondary)
                        .child(if loading { "Reading the board…" } else { "Pick a card on the Flow board" }),
                )
                .into_any_element();
        };
        let now = chrono::Utc::now();
        let commits = match (&card.branch, card.branch_name.as_deref()) {
            (Some(branch), _) => {
                let (name, tip) = (branch.name.clone(), branch.tip.clone());
                self.store.update(cx, |store, cx| store.commits(&name, &tip, cx))
            }
            (None, Some(name)) if card.origin == Origin::WorkingTree => {
                let (name, tip) = (name.to_string(), board.local.default_tip.clone());
                self.store.update(cx, |store, cx| store.commits(&name, &tip, cx))
            }
            _ => None,
        };
        let store = self.store.read(cx);
        let checks = store.checks(&card).to_vec();
        let agents = store.agents(&card, cx);
        let busy = store.busy(&card.key).map(|busy| busy.label.clone());
        let next = next_step(&card, &board, &checks);

        // Title, who, labels, age, sprint.
        let person = card.person.clone();
        let meta = h_flex()
            .gap(px(10.))
            .flex_wrap()
            .when_some(person, |this, person| {
                let name: SharedString = if person.you { "you".into() } else { person.name.clone().into() };
                this.child(avatar(&person, 20., &t))
                    .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(name))
            })
            .children(card.labels.iter().map(|label| label_chip(label, &t)))
            .children(model::age(card.updated, now).map(|age| {
                div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(age))
            }))
            .children(card.milestone.clone().map(|milestone| {
                div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(milestone))
            }));

        // The checklist.
        let mut tasks: Vec<AnyElement> = Vec::with_capacity(card.subtasks.len());
        for (ix, subtask) in card.subtasks.iter().enumerate() {
            let hover = ease(
                ease_id("flow-task-hover", ix as u64),
                if self.hovered == Some(ix) { 1. } else { 0. },
                HOVER_EASE,
                window,
                cx,
            );
            let done = subtask.done;
            let box_color = if done { t.accent } else { mix(t.line_number, t.accent, hover) };
            tasks.push(
                h_flex()
                    .id(("flow-task", ix))
                    .w_full()
                    .gap(px(9.))
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_none()
                            .size(px(15.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .border(px(1.3))
                            .border_color(box_color)
                            .when(done, |this| {
                                this.bg(t.accent)
                                    .child(Icon::new(IconName::Check).size(px(11.)).text_color(t.on_primary))
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(13.))
                            .text_color(if done { t.text_muted } else { t.text })
                            .child(SharedString::from(subtask.text.clone())),
                    )
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered = Some(ix);
                        } else if this.hovered == Some(ix) {
                            this.hovered = None;
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let Some((card, _)) = this.card(cx) else { return };
                        this.store.update(cx, |store, cx| store.toggle_subtask(&card, ix, window, cx));
                    }))
                    .into_any_element(),
            );
        }

        // The branch and its commits.
        let branch_line = match (&card.branch, &card.branch_name) {
            (Some(branch), _) => {
                let mut text = branch.name.clone();
                if branch.ahead > 0 {
                    text.push_str(&format!(" · ⇡{}", branch.ahead));
                }
                if branch.behind > 0 {
                    text.push_str(&format!(" ⇣{}", branch.behind));
                }
                text.push_str(&format!(" vs {}", board.local.default_branch));
                Some(text)
            }
            (None, Some(name)) if card.origin == Origin::WorkingTree => {
                Some(format!("{name} · {} uncommitted", card.dirty))
            }
            (None, Some(name)) => Some(format!("{name} · not checked out here")),
            (None, None) => None,
        };
        let commit_rows = (card.branch.is_some() || card.origin == Origin::WorkingTree)
            .then(|| self.render_commits(&card, &board, commits, &t));

        // Checks.
        let failing = checks.iter().filter(|check| check.state == CheckState::Fail).count();
        let pending = checks.iter().filter(|check| check.state == CheckState::Pending).count();
        let check_summary: Option<(SharedString, Hsla, bool)> = if failing > 0 {
            Some((format!("{failing} failing").into(), t.danger, false))
        } else if pending > 0 {
            Some((format!("{pending} running").into(), t.warning, false))
        } else if !checks.is_empty() {
            Some(("all passing".into(), t.status_done, false))
        } else {
            None
        };
        let show_checks = card.branch_name.is_some() || card.pr.is_some();
        let check_rows = show_checks.then(|| self.render_checks(&card, &board, &checks, &t, cx));

        // Agents on the branch.
        let agent_rows: Vec<AnyElement> = agents
            .iter()
            .enumerate()
            .map(|(ix, session)| {
                let state = session.read(cx);
                let color = session_color(state, &t);
                let running = is_running(state.status());
                let workspace = self.deps.workspace.clone();
                let session = session.clone();
                h_flex()
                    .id(("flow-agent", ix))
                    .w_full()
                    .h(px(30.))
                    .px(px(10.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(t.raised_bg)
                    .hover(|style| style.bg(t.hover_bg))
                    .child(agent_logo(state.info(), px(16.), &t))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .child(state.title()),
                    )
                    .child(div().flex_1())
                    .child(dot(7., if running { color } else { t.line_number }))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(if running { "working" } else { "idle" }),
                    )
                    .on_click(move |_, window, cx| {
                        let session = session.clone();
                        let workspace = workspace.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = workspace.update(cx, |workspace, cx| workspace.open_watch(session, window, cx));
                        });
                    })
                    .into_any_element()
            })
            .collect();

        let input = self.input.as_ref().map(|(kind, input, _)| {
            let hint = match kind {
                InputKind::Reviewers => "↵ request review · esc cancel",
                InputKind::BranchName => "↵ create the branch with your changes · esc cancel",
            };
            v_flex()
                .id("flow-card-input")
                .w_full()
                .gap(px(6.))
                .px(px(8.))
                .py(px(8.))
                .rounded(px(10.))
                .bg(t.panel_bg)
                .border_1()
                .border_color(t.accent_border)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        this.input = None;
                        cx.notify();
                    }
                }))
                .child(Input::new(input).appearance(false).small().text_size(px(13.)))
                .child(div().px(px(4.)).text_size(px(11.)).text_color(t.text_muted).child(hint))
        });

        let next = self.render_next(next, busy, &t, cx);
        root.child(
            v_flex()
                .id("flow-card-body")
                .flex_1()
                .min_h_0()
                .w_full()
                .gap(px(10.))
                .px(px(18.))
                .py(px(12.))
                .overflow_y_scrollbar()
                .child(
                    div()
                        .w_full()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(SharedString::from(card.title.clone())),
                )
                .child(meta)
                .when(!card.description.is_empty(), |this| {
                    this.child(
                        div()
                            .w_full()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(card.description.clone())),
                    )
                })
                .children(tasks)
                .when_some(branch_line, |this, line| {
                    this.child(Self::section("Branch", Some((line.into(), t.text_secondary, true)), &t))
                })
                .children(commit_rows.into_iter().flatten())
                .when(show_checks, |this| this.child(Self::section("Checks", check_summary, &t)))
                .children(check_rows.into_iter().flatten())
                .when(!agent_rows.is_empty(), |this| {
                    this.child(Self::section(
                        "Agents",
                        Some((format!("{} on this branch", agent_rows.len()).into(), t.text_muted, false)),
                        &t,
                    ))
                })
                .children(agent_rows)
                .child(div().flex_1().min_h(px(12.)))
                .children(input)
                .child(next),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // gpui_kit's glob exports a `test` macro; this keeps the built-in one.
    use core::prelude::v1::test;
    use std::path::PathBuf;
    use crate::panes::flow::{
        gh::{Pr, Repo},
        git::{LocalBranch, LocalRepo},
        model::Workflow,
    };

    fn board(gh: GhStatus) -> Board {
        Board {
            root: PathBuf::from("."),
            local: LocalRepo {
                default_branch: "main".into(),
                current: Some("feat/142-batch".into()),
                remote: Some("origin".into()),
                ..LocalRepo::default()
            },
            gh,
            gh_error: None,
            cards: vec![],
            workflow: Workflow::default(),
            ci: vec!["ci.yml".into()],
            milestone: None,
            todo_file: false,
            sample_file: None,
            loaded_at: chrono::Utc::now(),
        }
    }

    fn ready() -> GhStatus {
        GhStatus::Ready {
            login: "wren".into(),
            repo: Some(Repo {
                name_with_owner: "o/r".into(),
                url: String::new(),
                default_branch: Some("main".into()),
            }),
        }
    }

    fn working() -> Card {
        Card {
            key: "issue:142".into(),
            origin: Origin::Issue(142),
            id: "#142".into(),
            title: "Batch queue submits per frame".into(),
            description: "Submit once per frame.".into(),
            subtasks: vec![],
            labels: vec![],
            person: None,
            updated: None,
            milestone: None,
            column: Column::InProgress,
            branch: Some(LocalBranch {
                name: "feat/142-batch".into(),
                tip: "a".into(),
                upstream: None,
                gone: false,
                date: None,
                author: String::new(),
                email: String::new(),
                subject: String::new(),
                ahead: 3,
                behind: 0,
                merged: false,
                worktree: None,
                files: vec![],
            }),
            branch_name: Some("feat/142-batch".into()),
            pr: None,
            url: None,
            done: false,
            icon_file: None,
            dirty: 0,
        }
    }

    fn failing() -> Vec<Check> {
        vec![Check {
            name: "cmake build".into(),
            state: CheckState::Fail,
            detail: Some("queue.cpp:13".into()),
            url: None,
        }]
    }

    #[test]
    fn failing_build_suggests_fixing_then_review() {
        let next = next_step(&working(), &board(ready()), &failing());
        assert_eq!(
            next.text,
            "Fix the failing cmake build, then move to Review. Dove pushes feat/142-batch and opens a draft PR into main that runs ci.yml."
        );
        assert_eq!(next.primary.unwrap().action, Action::FixWithAgent);
        assert_eq!(next.secondary.unwrap().action, Action::Move(Column::Review));
    }

    #[test]
    fn local_mode_offers_connect_and_local_merge() {
        let next = next_step(&working(), &board(GhStatus::SignedOut), &[]);
        assert_eq!(next.primary.unwrap().action, Action::Connect);
        assert_eq!(next.secondary.unwrap().action, Action::Move(Column::Merged));
        assert!(next.text.starts_with("Connect GitHub to open a pull request, or merge it locally: Dove squashes"));
    }

    #[test]
    fn review_steps_follow_the_pr() {
        let mut card = working();
        card.column = Column::Review;
        card.pr = Some(Pr {
            number: 88,
            title: String::new(),
            state: PrState::Open,
            draft: true,
            head: "feat/142-batch".into(),
            base: "main".into(),
            author: None,
            labels: vec![],
            updated: None,
            merged_at: None,
            url: "https://github.com/o/r/pull/88".into(),
            review: ReviewDecision::Required,
            checks: vec![],
            closes: vec![],
            body: String::new(),
            milestone: None,
        });
        let next = next_step(&card, &board(ready()), &[]);
        assert_eq!(next.primary.unwrap().action, Action::Ready);
        card.pr.as_mut().unwrap().draft = false;
        card.pr.as_mut().unwrap().review = ReviewDecision::Approved;
        let next = next_step(&card, &board(ready()), &[]);
        assert_eq!(next.text, "Approved. Merge it: Dove squash-merges #88 into main and closes issue #142.");
        assert_eq!(next.primary.unwrap().action, Action::Move(Column::Merged));
    }

    #[test]
    fn prompts_name_the_branch_and_failures() {
        let prompt = agent_prompt(&working(), &failing(), true);
        assert!(prompt.contains("On branch `feat/142-batch` (#142 Batch queue submits per frame)"));
        assert!(prompt.contains("- cmake build: queue.cpp:13"));
        let prompt = agent_prompt(&working(), &[], false);
        assert!(prompt.starts_with("Work on #142: Batch queue submits per frame\n\nSubmit once per frame.\n"));
    }
}
