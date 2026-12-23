//! The commit box at the foot of the left column: the message (or "Write
//! it" for AI to write it from what is staged), Amend, and the Commit split
//! button whose ▾ offers Commit and push, Commit to a new branch, Amend last
//! commit and Undo last commit. A commit that takes files kept from a task
//! names the agents that made them in its trailers.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Banner, ChangesPage, ai,
    menu::{Item, Row},
    model::{self, Mine, Staged},
};
use crate::{
    kit::{Control as _, Role},
    theme::{Tokens, tokens, with_alpha},
};

pub struct CommitState {
    pub message: Entity<TextareaState>,
    pub amend: bool,
    /// The commit Amend replaces is already pushed.
    pub amend_pushed: bool,
    /// AI wrote the message from this many staged files.
    pub written_from: Option<usize>,
    pub writing: bool,
    /// Commit to a new branch: its name.
    pub branch: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

impl CommitState {
    pub fn new(window: &mut Window, cx: &mut Context<ChangesPage>) -> Self {
        let message = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Message"));
        Self { message, amend: false, amend_pushed: false, written_from: None, writing: false, branch: None, _subscriptions: Vec::new() }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.message.update(cx, |message, cx| message.focus(window, cx));
    }
}

/// What a commit does after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Nothing,
    Push,
}

impl ChangesPage {
    pub(super) fn render_commit_box(&mut self, mine: &[Mine], window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let staged = mine.iter().filter(|file| file.staged != Staged::No).count();
        let empty = self.commit.message.read(cx).value().trim().is_empty();
        let amend = self.commit.amend;
        let can_commit = (staged > 0 || amend) && self.busy.is_none();
        let written = self.commit.written_from.filter(|_| !empty);
        let mut message = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .w_full()
            .min_h(px(72.))
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(t.input_bg)
            // Just written: blue. Under the Commit ▾ menu, the box is plain
            // again (96 tall), as the design shows it there.
            .map(|this| {
                if written.is_some() && self.menu.is_none() {
                    this.border(px(1.5)).border_color(t.blue)
                } else {
                    this.border_1().border_color(t.border_default)
                }
            })
            // Cmd+Enter (Ctrl+Enter off macOS) commits, with Shift and
            // pushes: bound in this context over the message's own keys.
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.commit.focus(window, cx);
                }),
            )
            .key_context(crate::actions::COMMIT_CONTEXT)
            .on_action(cx.listener(|this, _: &crate::actions::CommitStaged, window, cx| this.commit(Then::Nothing, window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::CommitAndPush, window, cx| this.commit(Then::Push, window, cx)));
        if empty {
            message = message.child(
                div()
                    .flex()
                    .items_start()
                    .child(div().flex_1().child(message_text(&self.commit.message, &t)))
                    .child(self.write_it_button(&t, cx)),
            );
        } else {
            let written_row = |files: usize, writing: bool, cx: &mut Context<Self>| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("Written from {files} staged {}", if files == 1 { "file" } else { "files" })),
                    )
                    .child(
                        div()
                            .id("changes-rewrite")
                            .control(accesskit::Role::Button, "Rewrite the message with AI", &t)
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, window, cx| this.write_message(window, cx)))
                            .child(div().text_size(px(11.5)).text_color(t.purple).child(if writing {
                                "Writing\u{2026}"
                            } else {
                                "Rewrite"
                            }))
                            .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.purple)),
                    )
            };
            let editing = self.commit.message.read(cx).focus_handle(cx).is_focused(window);
            match written {
                // AI's message, not being edited: its title over its body,
                // as the design shows it. A click edits it.
                Some(files) if !editing && !self.commit.writing => {
                    let value = self.commit.message.read(cx).value().to_string();
                    let (title, body) = value.split_once('\n').map_or((value.as_str(), ""), |(title, body)| (title, body.trim()));
                    message = message
                        .h(px(if self.menu.is_none() { 112. } else { 96. }))
                        .gap(px(6.))
                        .child(
                            div()
                                .id("changes-message-shown")
                                .control(accesskit::Role::Button, format!("Commit message: {title}. Edit it"), &t)
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .gap(px(6.))
                                .overflow_hidden()
                                .cursor_text()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit.message.update(cx, |input, cx| input.focus(window, cx));
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .truncate()
                                        .child(title.to_string()),
                                )
                                .when(!body.is_empty(), |this| {
                                    this.child(
                                        div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(body.to_string()),
                                    )
                                }),
                        )
                        .child(written_row(files, false, cx));
                }
                _ => {
                    let writing = self.commit.writing;
                    message = message
                        .child(message_text(&self.commit.message, &t))
                        .when_some(written, |this, files| this.child(div().pt(px(4.)).child(written_row(files, writing, cx))));
                }
            }
        }
        let branch = self.commit.branch.clone().map(|branch| {
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .h(px(28.))
                .px(px(10.))
                .rounded(px(7.))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border_subtle)
                .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted))
                .child(div().flex_1().child(Input::new(&branch).appearance(false).px_0().py_0().text_size(px(12.5))))
        });
        let label = model::commit_label(staged, amend);
        let button = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(26.))
            .rounded(px(7.))
            .bg(if can_commit { t.primary } else { t.surface_step(0.2) })
            .text_color(t.on_primary)
            .child(
                div()
                    .id("changes-commit")
                    .control(accesskit::Role::Button, self.busy.clone().unwrap_or(label.clone().into()), &t)
                    .aria_disabled(!can_commit)
                    .h_full()
                    .flex()
                    .items_center()
                    .px(px(11.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(can_commit, |this| {
                        this.cursor_pointer().on_click(cx.listener(|this, _, window, cx| this.commit(Then::Nothing, window, cx)))
                    })
                    .child(self.busy.clone().unwrap_or(label.into())),
            )
            // The divider and the menu half's hover are the button's own ink,
            // faint: dark on Dark's light button, light on Light's dark one.
            .child(div().w(px(1.)).h_full().bg(t.on_primary.opacity(0.15)))
            .child(
                div()
                    .id("changes-commit-menu")
                    .control(accesskit::Role::Button, "More ways to commit", &t)
                    .h_full()
                    .flex()
                    .items_center()
                    .px(px(7.))
                    .rounded_r(px(7.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.on_primary.opacity(0.12)))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        // The menu takes the focus: the message shows as
                        // written, not as being edited, under it.
                        this.focus_handle.focus(window, cx);
                        this.open_commit_button_menu(staged, event.position(), cx)
                    }))
                    .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.on_primary)),
            );
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(8.))
            .pt(px(10.))
            .pb(px(12.))
            .px(px(12.))
            .border_t_1()
            .border_color(t.border_subtle)
            .children(branch)
            .child(message)
            .when(amend && self.commit.amend_pushed, |this| {
                this.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(t.yellow))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(t.text_secondary)
                                .child("This commit is already pushed. Amending it means replacing the remote's copy when you push next."),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("changes-amend")
                            .control(accesskit::Role::CheckBox, "Amend", &t)
                            .aria_toggled(if amend { accesskit::Toggled::True } else { accesskit::Toggled::False })
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| this.set_amend(!this.commit.amend, window, cx)))
                            .child(super::files::checkbox(if amend { Staged::All } else { Staged::No }, &t))
                            .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Amend")),
                    )
                    .child(div().flex_1())
                    .child(button),
            )
            .into_any_element()
    }

    fn write_it_button(&self, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("changes-write-it")
            .control(accesskit::Role::Button, "Write the message with AI", t)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(px(20.))
            .pl(px(6.))
            .pr(px(7.))
            .rounded(px(5.))
            .border_1()
            .border_color(with_alpha(t.purple, 0x66))
            .cursor_pointer()
            .hover(|this| this.bg(with_alpha(t.purple, 0x14)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.write_message(window, cx)))
            .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
            .child(div().text_size(px(11.5)).text_color(t.purple).child(if self.commit.writing { "Writing\u{2026}" } else { "Write it" }))
    }

    /// Write it: AI writes the message from what is staged.
    fn write_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if self.commit.writing {
            return;
        }
        let files = self.deps.project.read(cx).git().map_or(0, |git| git.files.iter().filter(|file| file.staged.is_some()).count());
        if files == 0 {
            Self::fail(window, cx, "Stage some changes first: the message is written from what is staged.");
            return;
        }
        self.commit.writing = true;
        // What the box held: a message typed while AI writes stays.
        let was = self.commit.message.read(cx).value().to_string();
        cx.notify();
        let system = ai::commit_system(&crate::pages::settings::git::message_style(&root));
        let job = cx.background_executor().spawn(async move {
            let staged = dove_git::sync::staged_patch(&root).map_err(|error| format!("{error:#}"))?;
            dove_agents::native::complete(ai::ROLE, system, &ai::commit_prompt(&staged)).map_err(|error| format!("{error:#}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.commit.writing = false;
                match answer {
                    Ok(_) if this.commit.message.read(cx).value() != was.as_str() => {}
                    Ok(answer) => {
                        let text = ai::commit_message(&answer);
                        this.commit.message.update(cx, |message, cx| message.set_value(text, window, cx));
                        this.commit.written_from = Some(files);
                    }
                    Err(error) => Self::fail(window, cx, error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Amend: the box starts from the message being replaced, and warns
    /// when that commit is already pushed.
    fn set_amend(&mut self, amend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.commit.amend = amend;
        self.commit.amend_pushed = amend && self.root.as_deref().is_some_and(|root| dove_git::sync::on_upstream(root, "HEAD"));
        if amend
            && self.commit.message.read(cx).value().trim().is_empty()
            && let Some(root) = self.root.as_deref()
            && let Ok(Some(previous)) = dove_git::head_message(root)
        {
            self.commit.message.update(cx, |message, cx| message.set_value(previous.trim_end().to_string(), window, cx));
        }
        cx.notify();
    }

    /// Commit's ▾.
    fn open_commit_button_menu(&mut self, staged: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        let head = self.snapshot.as_ref().and_then(|snapshot| snapshot.log.first().map(|commit| commit.short_id().to_string()));
        let mut rows = vec![
            Row::Item(
                Item::new("Commit", |this, _, window, cx| this.commit(Then::Nothing, window, cx))
                    .checked(true)
                    .keys(crate::palette::keys_for(&crate::actions::CommitStaged, cx).unwrap_or_default()),
            ),
            Row::Item(
                Item::new("Commit and push", |this, _, window, cx| this.commit(Then::Push, window, cx))
                    .keys(crate::palette::keys_for(&crate::actions::CommitAndPush, cx).unwrap_or_default()),
            ),
            Row::Item(Item::new("Commit to a new branch\u{2026}", |this, _, window, cx| this.start_branch_commit(window, cx))),
        ];
        if let Some(head) = head {
            rows.push(Row::Sep);
            rows.push(Row::Item(Item::new("Amend last commit", |this, _, window, cx| this.set_amend(true, window, cx)).note(head)));
            rows.push(Row::Item(
                Item::new("Undo last commit", |this, _, window, cx| {
                    this.run_git(
                        "Undoing the commit",
                        |root| {
                            let pushed = dove_git::sync::on_upstream(&root, "HEAD");
                            dove_git::sync::undo_last_commit(&root).map(|()| pushed)
                        },
                        |_, result, window, cx| match result {
                            Ok(pushed) => tell_if_pushed(pushed, window, cx),
                            Err(error) => Self::fail(window, cx, format!("{error:#}")),
                        },
                        window,
                        cx,
                    )
                })
                .note("keeps the changes"),
            ));
        }
        let _ = staged;
        // Above the button over the message's top, its left edge 6px in
        // from the box's, as the design places it.
        self.open_menu(point(at.x - px(260.), at.y - px(207.)), 270., rows, cx);
    }

    /// Commit to a new branch: ask for its name over the message.
    fn start_branch_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name the new branch"));
        let subscription = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => {
                let name = input.read(cx).value().to_string();
                this.commit.branch = None;
                this.commit_on_branch(name, window, cx);
            }
            InputEvent::Blur if input.read(cx).value().is_empty() => {
                this.commit.branch = None;
                cx.notify();
            }
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.commit.branch = Some(input);
        self.commit._subscriptions = vec![subscription];
        cx.notify();
    }

    fn commit_on_branch(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((message, agents, tasks)) = self.commit_message(window, cx) else { return };
        self.run_git(
            "Committing",
            move |root| {
                let before = dove_git::sync::head_now(&root);
                dove_git::sync::create_branch(&root, &name, None)?;
                commit_made(&root, &dove_git::sync::with_trailers(&message, &agents, &tasks), false).map_err(|error| {
                    // Back where you were: the branch goes with the failed commit.
                    match dove_git::sync::drop_new_branch(&root, name.trim(), &before) {
                        Ok(()) => error,
                        Err(back) => anyhow::anyhow!("{error:#}\nYou are still on {}: {back:#}", name.trim()),
                    }
                })
            },
            |this, result, window, cx| this.committed(result, Then::Nothing, window, cx),
            window,
            cx,
        );
    }

    /// The message to commit with and the agents and tasks to name, or why
    /// not.
    fn commit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(String, Vec<String>, Vec<String>)> {
        let message = self.commit.message.read(cx).value().to_string();
        if message.trim().is_empty() {
            Self::fail(window, cx, "Write a commit message first, or let AI write it.");
            self.commit.focus(window, cx);
            return None;
        }
        // The agents and tasks behind the staged files you kept from tasks.
        let staged: Vec<String> = self
            .deps
            .project
            .read(cx)
            .git()
            .map(|git| git.files.iter().filter(|file| file.staged.is_some()).map(|file| file.path.clone()).collect())
            .unwrap_or_default();
        let mut agents: Vec<String> = Vec::new();
        let mut tasks: Vec<String> = Vec::new();
        for path in &staged {
            if let Some((role, task)) = self.kept_from.get(path) {
                if *role != Role::Ai {
                    agents.push(role.label().to_string());
                }
                tasks.push(task.clone());
            }
        }
        Some((message, agents, tasks))
    }

    /// Commit what is staged (amending when asked), then push if asked.
    pub(super) fn commit(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some((message, agents, tasks)) = self.commit_message(window, cx) else { return };
        let amend = self.commit.amend;
        self.run_git(
            if amend { "Amending" } else { "Committing" },
            move |root| commit_made(&root, &dove_git::sync::with_trailers(&message, &agents, &tasks), amend),
            move |this, result, window, cx| this.committed(result, then, window, cx),
            window,
            cx,
        );
    }

    fn committed(&mut self, result: anyhow::Result<dove_git::sync::Made>, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(made) => {
                self.banner = Some(Banner::Committed { made });
                self.commit.amend = false;
                self.commit.written_from = None;
                self.commit.message.update(cx, |message, cx| message.set_value("", window, cx));
                // The files just committed no longer need their agents named,
                // nor a place after yours.
                if let Some(git) = self.deps.project.read(cx).git() {
                    let staged: Vec<String> = git.files.iter().filter(|file| file.staged.is_some()).map(|file| file.path.clone()).collect();
                    for path in staged {
                        self.kept_from.remove(&path);
                        if self.kept_order.remove(&path).is_some() {
                            self.kept_order_gen = self.kept_order_gen.wrapping_add(1);
                        }
                    }
                }
                self.pushed_hint = true;
                // Settings › Git and GitHub › Push after committing.
                let always = self.root.as_deref().is_some_and(crate::pages::settings::git::push_after_commit);
                if then == Then::Push || always {
                    self.push(window, cx);
                }
            }
            Err(error) => Self::fail(window, cx, format!("Commit failed: {error:#}")),
        }
    }
}

/// Commit `message` (amending when asked), noting where HEAD was so the
/// banner's Undo takes back exactly this commit.
fn commit_made(root: &std::path::Path, message: &str, amend: bool) -> anyhow::Result<dove_git::sync::Made> {
    let (before, _) = dove_git::sync::head_now(root);
    dove_git::commit(root, message, amend)?;
    dove_git::sync::Made::now(root, before, amend)
}

/// After a commit was undone: when it was already pushed, say that the
/// remote keeps it until a push replaces it.
pub(super) fn tell_if_pushed(pushed: bool, window: &mut Window, cx: &mut App) {
    if pushed {
        crate::workspace::notify(
            window,
            cx,
            crate::project::NoticeLevel::Info,
            "That commit was already pushed, so the remote still has it. Once you commit again, Push offers to replace it there.",
        );
    }
}

/// The message's text area, its text where the box's padding puts it: the
/// smallest size has no inset above and 4px at the sides, which the margins
/// take back. The placeholder is faint ink, as the design draws it.
pub(super) fn message_text(state: &Entity<TextareaState>, t: &Tokens) -> impl IntoElement {
    div().mx(px(-4.)).child(Textarea::new(state).appearance(false).xsmall().text_size(px(12.5)).placeholder_color(t.text_faint))
}
