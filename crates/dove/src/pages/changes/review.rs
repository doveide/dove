//! Reviewing a task (frame "Changes tab · reviewing a task"): its files on
//! the left with what was viewed and Undo all / Keep all, the picked file in
//! the middle with Viewed and Next file and who wrote it for which step of
//! the plan, and on the right what the task was about: what you asked, what
//! changed, the checks its agents ran, and a box to send it back to its
//! Worker. When every file is kept or undone the task is reviewed.

use std::{collections::HashSet, path::Path, sync::Arc};

use dove_agents::{Item, PlanStatus, ToolKind, ToolStatus};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ChangesPage, Group,
    diff::SectionKind,
    files::{counts_label, link},
    opened::back_button,
};
use crate::{
    agents::AgentSession,
    changes::{ChangeSet, FileId, edits},
    kit::{Btn, Control as _, Role, role_icon, section_label},
    panes::file_icon,
    tasks,
    theme::{Tokens, tokens, with_alpha},
};

pub struct Review {
    pub session: Entity<AgentSession>,
    pub set: Entity<ChangeSet>,
    pub picked: Option<FileId>,
    pub viewed: HashSet<FileId>,
    /// Only this agent's files.
    pub agent: Option<Arc<str>>,
    /// The binary picked instead of a file: its analysis ([`super::binary`]).
    pub binary: Option<String>,
    pub viewed_binaries: HashSet<String>,
    /// The binary review's selected row.
    pub binary_row: usize,
}

impl Review {
    pub fn new(session: Entity<AgentSession>, set: Entity<ChangeSet>, agent: Option<Arc<str>>) -> Self {
        Self { session, set, picked: None, viewed: HashSet::new(), agent, binary: None, viewed_binaries: HashSet::new(), binary_row: 0 }
    }
}

impl ChangesPage {
    /// The three columns while reviewing; `None` when the task is gone.
    pub(super) fn render_review(&mut self, groups: &[Group], window: &mut Window, cx: &mut Context<Self>) -> Option<[AnyElement; 3]> {
        let t = tokens(cx);
        let super::Mode::Review(review) = &mut self.mode else { return None };
        let session = review.session.clone();
        let set = review.set.clone();
        let agent = review.agent.clone();
        let all = super::task_files(&session, &set, cx);
        let files: Vec<_> = all.into_iter().filter(|file| agent.as_ref().is_none_or(|agent| file.agents.contains(agent))).collect();
        // What the task changed in binaries' analysis, listed first.
        let binaries = if agent.is_none() { self.task_binaries(&session, cx) } else { Vec::new() };
        let super::Mode::Review(review) = &mut self.mode else { return None };
        if files.is_empty() && binaries.is_empty() {
            return None;
        }
        if review.binary.as_ref().is_some_and(|id| !binaries.iter().any(|binary| &binary.binary_id == id)) {
            review.binary = None;
        }
        if review.binary.is_none() && review.picked.is_none_or(|id| !files.iter().any(|file| file.id == id)) {
            review.picked = files.iter().find(|file| !review.viewed.contains(&file.id)).or(files.first()).map(|file| file.id);
            if review.picked.is_none() {
                review.binary = binaries.first().map(|binary| binary.binary_id.clone());
            }
        }
        let picked_binary = review.binary.clone();
        let binary_row = review.binary_row;
        let viewed_binaries = review.viewed_binaries.clone();
        let picked = review.picked.filter(|_| picked_binary.is_none());
        let viewed = review.viewed.clone();
        let task = tasks::summarize(&session, cx);
        let _ = groups;
        let group = files.first().map(|first| Group {
            role: super::file_role(&session, first, cx),
            task: task.clone(),
            set: set.clone(),
            files: files.clone(),
        });
        let file = picked.and_then(|picked| files.iter().find(|file| file.id == picked)).cloned();
        if let Some(picked) = picked {
            self.ensure_diff(vec![(SectionKind::Agent, set.clone(), picked)], cx);
        }

        // Left: the task and its files.
        let roles = task_roles(&session, &files, cx);
        // By the agents' names ("Parser and Docs"), the task's own as AI.
        let mut agents: Vec<SharedString> = Vec::new();
        for file in &files {
            let who = super::file_agent(&session, file, cx);
            if !agents.contains(&who) {
                agents.push(who);
            }
        }
        let names: Vec<&str> = agents.iter().map(|name| &**name).collect();
        let who = match names.as_slice() {
            [] => tasks::LEAD_NAME.to_string(),
            [one] => (*one).to_string(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        };
        let minutes = task.elapsed.as_secs() / 60;
        let age = if minutes < 1 {
            "just now".to_string()
        } else if minutes < 60 {
            format!("{minutes} min")
        } else {
            tasks::age(task.elapsed, true)
        };
        let done = files.iter().filter(|file| viewed.contains(&file.id)).count()
            + binaries.iter().filter(|binary| viewed_binaries.contains(&binary.binary_id)).count();
        let total = files.len() + binaries.len();
        let progress = if total == 0 { 0. } else { done as f32 / total as f32 };
        let mut list = div().id("changes-review-files").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().gap(px(1.)).p(px(6.));
        for binary in &binaries {
            let selected = picked_binary.as_ref() == Some(&binary.binary_id);
            list = list.child(self.render_binary_row(binary, selected, viewed_binaries.contains(&binary.binary_id), cx));
        }
        for row in &files {
            let selected = Some(row.id) == picked;
            let seen = viewed.contains(&row.id);
            let path = row.new_path.clone().or_else(|| row.old_path.clone()).unwrap_or_default();
            let (name, _) = super::model::name_and_folder(&row.display);
            let role = super::file_role(&session, row, cx);
            let id = row.id;
            let (comment_count, comment_to_check) =
                super::comments::file_badge_counts(Some(&session), self.root.as_deref(), &row.display, cx);
            list = list.child(
                div()
                    .id(SharedString::from(format!("review:{}", row.display)))
                    .control(accesskit::Role::ListItem, row.display.clone(), &t)
                    .aria_selected(selected)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(7.))
                    .h(px(26.))
                    .pl(px(10.))
                    .pr(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
                    .when(!selected, |this| this.hover(|this| this.bg(t.veil(0x0f))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let super::Mode::Review(review) = &mut this.mode {
                            review.picked = Some(id);
                            review.binary = None;
                        }
                        this.diff.reset();
                        cx.notify();
                    }))
                    .child(div().flex().flex_none().size(px(14.)).items_center().justify_center().child(if seen {
                        Icon::new(IconName::Check).size(px(14.)).text_color(t.green).into_any_element()
                    } else {
                        div().size(px(5.)).rounded(px(3.)).bg(t.text_faint).into_any_element()
                    }))
                    .child(file_icon(&path, t.text_secondary, &t).size(px(14.)))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.5))
                            .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                            .text_color(if seen && !selected { t.text_secondary } else { t.text })
                            .child(name),
                    )
                    .when(role == Role::Tester, |this| this.child(role_icon(Role::Tester, 15., &t)))
                    .child(div().flex_1())
                    .when(comment_count > 0, |this| this.child(super::comments::file_comment_badge(comment_count, comment_to_check, &t)))
                    .when_some(row.counts, |this, counts| this.child(counts_label(counts.added, counts.removed, 11.5, &t))),
            );
        }
        let count = total;
        let (undo_set, undo_session) = (set.clone(), session.clone());
        let keep = group.clone();
        let keep_session = session.clone();
        let left = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.chrome_bg)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .h(px(44.))
                    .px(px(10.))
                    .border_b_1()
                    .border_color(t.veil(0x0f))
                    .child(back_button(
                        "changes-review-back",
                        "All changes",
                        &t,
                        cx.listener(|this, _, _, cx| {
                            this.mode = super::Mode::Changes;
                            this.diff.reset();
                            cx.notify();
                        }),
                    ))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Reviewing")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(6.))
                    .py(px(12.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(t.veil(0x0f))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(task.title.clone()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .children(roles.iter().map(|role| role_icon(*role, if *role == Role::Worker { 13. } else { 15. }, &t)))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("{who} · {age}"))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(4.))
                                    .rounded(px(2.))
                                    .bg(t.veil(0x1a))
                                    .child(div().h_full().w(relative(progress)).rounded(px(2.)).bg(t.green)),
                            )
                            .child(
                                div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!("{done} of {count} viewed")),
                            ),
                    ),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(8.))
                    .p(px(12.))
                    .border_t_1()
                    .border_color(t.veil(0x12))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(Btn::new("changes-undo-all", "Undo all").on_click(cx.listener(move |this, _, window, cx| {
                                this.settle_task_binaries(&undo_session, false, window, cx);
                                this.undo_agent(undo_set.clone(), undo_session.clone(), None, window, cx)
                            })))
                            .child(div().flex_1())
                            .child(
                                Btn::new("changes-keep-all", format!("Keep all {}", super::model::files(count)))
                                    .primary()
                                    .large()
                                    .on_click(cx.listener(move |this, _, window, cx| match &keep {
                                        // Keeping the group keeps its binaries' changes too.
                                        Some(keep) => this.keep_group(keep, cx),
                                        None => {
                                            this.settle_task_binaries(&keep_session, true, window, cx);
                                            this.after_settle(keep_session.clone(), cx)
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(16.))
                            .text_color(t.text_muted)
                            .child("Keeping moves them into Your changes. Nothing is committed."),
                    ),
            );

        // Middle: the file, or the binary's analysis.
        let middle = match (&picked_binary, file, group) {
            (Some(binary), _, _) => {
                let seen = viewed_binaries.contains(binary);
                self.render_binary_review(&session, binary, seen, binary_row, cx)
            }
            (None, Some(file), Some(group)) => {
                let path = file.new_path.clone().or_else(|| file.old_path.clone()).unwrap_or_default();
                let display = file.display.to_string();
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .bg(t.panel_bg)
                    .child(self.render_diff_header(&path, &display, true, Some(viewed.contains(&file.id)), &t, cx))
                    .child(self.render_attribution(&group, &file, true, &t, cx))
                    .child(self.render_body(&path, true, window, cx))
                    .into_any_element()
            }
            _ => return None,
        };

        // Right: what the task was about.
        let right = self.render_about(&session, &task, &t, cx);
        Some([left.into_any_element(), middle.into_any_element(), right])
    }

    fn render_about(
        &mut self,
        session: &Entity<AgentSession>,
        task: &tasks::TaskSummary,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = session.read(cx);
        let asked = s.items().iter().find_map(|item| match item {
            Item::User { text, .. } => Some(text.trim().to_string()),
            _ => None,
        });
        let answer = s.items().iter().rev().find_map(|item| match item {
            Item::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        });
        let checks = checks(s.items());
        let reviewed = task.agents.iter().any(|agent| agent.role == Role::Reviewer);
        let chat = session.clone();
        let block =
            |t: &Tokens| div().flex().flex_col().flex_none().gap(px(6.)).py(px(12.)).px(px(14.)).border_b_1().border_color(t.veil(0x0f));
        let mut column = div().flex().flex_col().size_full().bg(t.chrome_bg).child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(44.))
                .px(px(14.))
                .border_b_1()
                .border_color(t.veil(0x0f))
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("About this task"))
                .child(div().flex_1())
                .child({
                    // Not in the design: opening a pull request described
                    // from this task's run, kept in the design's words.
                    let session = session.clone();
                    link("changes-open-pr", "Open PR", t.blue, t, move |_, window, cx| {
                        crate::pr_flock::describe::open_for_task(&session, window, cx)
                    })
                    .text_size(px(12.))
                    .managed_tooltip_at(gpui_kit::component::Placement::Bottom, |window, cx| {
                        Tooltip::new("Open a pull request, described from this task's run").build(window, cx)
                    })
                })
                .child(div().w(px(12.)))
                .child(
                    link(
                        "changes-open-chat",
                        "Open chat",
                        t.blue,
                        t,
                        cx.listener(move |this, _, window, cx| this.open_chat(chat.clone(), window, cx)),
                    )
                    .text_size(px(12.)),
                ),
        );
        let mut scroll = div().id("changes-about").flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
        if let Some(asked) = asked {
            scroll = scroll.child(
                block(t).child(section_label("You asked", t.text_muted)).child(
                    div()
                        .w_full()
                        .py(px(8.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .bg(with_alpha(t.blue, 0x1a))
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .text_color(t.text)
                        .child(asked),
                ),
            );
        }
        if let Some(answer) = answer {
            let mut did = block(t).gap(px(7.)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                    .child(section_label("What changed", t.text_muted)),
            );
            for point in what_changed(&answer) {
                did = did.child(
                    div()
                        .flex()
                        .w_full()
                        .gap(px(7.))
                        .child(div().flex_none().text_size(px(12.5)).text_color(t.text_muted).child("•"))
                        .child(div().flex_1().min_w_0().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(point)),
                );
            }
            scroll = scroll.child(did);
        }
        let mut block_checks = block(t).child(section_label("Checks", t.text_muted));
        if checks.is_empty() {
            block_checks =
                block_checks.child(div().text_size(px(12.)).text_color(t.text_muted).child("No tests or checks ran in this task."));
        }
        for check in &checks {
            let (icon, color) = if check.passed { (IconName::CircleCheck, t.green) } else { (IconName::CircleX, t.red) };
            block_checks = block_checks.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(Icon::new(icon).size(px(12.)).text_color(color))
                    .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text).child(check.command.clone()))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(check.result.clone())),
            );
        }
        block_checks = block_checks.child(
            div().flex().items_center().gap(px(7.)).child(Icon::new(IconName::Eye).size(px(15.)).text_color(t.teal)).child(
                div().text_size(px(12.)).text_color(t.text_muted).child(if reviewed {
                    "Reviewed by Reviewer"
                } else {
                    "Not reviewed by Reviewer"
                }),
            ),
        );
        scroll = scroll.child(block_checks);
        column = column.child(scroll);
        let send = session.clone();
        column
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(8.))
                    .p(px(12.))
                    .border_t_1()
                    .border_color(t.veil(0x12))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Want something different?"))
                    .child(
                        div()
                            .h(px(70.))
                            .py(px(8.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(t.input_bg)
                            .border_1()
                            .border_color(t.veil(0x1a))
                            .child(super::commit::message_text(&self.ask, t)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).child("The task goes back to Working"))
                            .child(
                                Btn::new("changes-send-back", "Send")
                                    .primary()
                                    .on_click(cx.listener(move |this, _, window, cx| this.send_back(send.clone(), window, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Send the box's words to the task's agents: it goes back to Working.
    fn send_back(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ask.read(cx).value().trim().to_string();
        if text.is_empty() {
            self.ask.update(cx, |ask, cx| ask.focus(window, cx));
            return;
        }
        session.update(cx, |session, cx| session.prompt(text, Vec::new(), cx));
        self.ask.update(cx, |ask, cx| ask.set_value("", window, cx));
        self.mode = super::Mode::Changes;
        self.diff.reset();
        cx.notify();
    }

    pub(super) fn toggle_viewed(&mut self, cx: &mut Context<Self>) {
        if let super::Mode::Review(review) = &mut self.mode {
            if let Some(binary) = review.binary.clone() {
                if !review.viewed_binaries.remove(&binary) {
                    review.viewed_binaries.insert(binary);
                }
            } else if let Some(id) = review.picked
                && !review.viewed.remove(&id)
            {
                review.viewed.insert(id);
            }
        }
        cx.notify();
    }

    /// Mark the file viewed and show the next one not viewed, in the list's
    /// order (the order the agents wrote them).
    pub(super) fn next_review_file(&mut self, cx: &mut Context<Self>) {
        let super::Mode::Review(review) = &self.mode else { return };
        let (session, one_agent) = (review.session.clone(), review.agent.is_some());
        let binaries: Vec<String> =
            if one_agent { Vec::new() } else { self.task_binaries(&session, cx).into_iter().map(|binary| binary.binary_id).collect() };
        let super::Mode::Review(review) = &mut self.mode else { return };
        let agent = review.agent.clone();
        // The binaries come first, as listed.
        let rows: Vec<Result<String, FileId>> = binaries
            .into_iter()
            .map(Ok)
            .chain(
                super::task_files(&review.session, &review.set, cx)
                    .into_iter()
                    .filter(|file| agent.as_ref().is_none_or(|agent| file.agents.contains(agent)))
                    .map(|file| Err(file.id)),
            )
            .collect();
        let current = match &review.binary {
            Some(binary) => Some(Ok(binary.clone())),
            None => review.picked.map(Err),
        };
        match &current {
            Some(Ok(binary)) => {
                review.viewed_binaries.insert(binary.clone());
            }
            Some(Err(id)) => {
                review.viewed.insert(*id);
            }
            None => {}
        }
        let at = current.and_then(|current| rows.iter().position(|row| *row == current)).unwrap_or(0);
        let next = rows
            .iter()
            .cycle()
            .skip(at + 1)
            .take(rows.len())
            .find(|row| match row {
                Ok(binary) => !review.viewed_binaries.contains(binary),
                Err(id) => !review.viewed.contains(id),
            })
            .cloned();
        match next {
            Some(Ok(binary)) => {
                review.binary = Some(binary);
                review.binary_row = 0;
            }
            Some(Err(id)) => {
                review.binary = None;
                review.picked = Some(id);
                self.diff.reset();
            }
            None => {}
        }
        cx.notify();
    }
}

/// The roles that changed `files`, Worker first.
fn task_roles(session: &Entity<AgentSession>, files: &[crate::changes::ChangeFile], cx: &App) -> Vec<Role> {
    let mut roles: Vec<Role> = Vec::new();
    for file in files {
        let role = super::file_role(session, file, cx);
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    roles.sort_by_key(|role| match role {
        Role::Worker => 0,
        Role::Tester => 1,
        Role::Reviewer => 2,
        Role::Ai => 3,
    });
    roles
}

/// The plan step a file's last edit was made for: "step 2: work out where
/// a dragged tab lands". `None` when the task had no plan then. The plan
/// item shows the plan as it is now, so the step comes from the last plan
/// call before the edit, whose answer marks the step under way ("[>] 2
/// Work out where a dragged tab lands"); a plan item is the fallback, for
/// agents whose plans arrive as items of their own.
pub fn step_of_edit(items: &[Item], cwd: &Path, path: &Path) -> Option<String> {
    let edit = items.iter().rposition(|item| match item {
        Item::Tool(call) if matches!(call.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => {
            edits::edited_path(call, cwd).is_some_and(|edited| edited == path)
        }
        _ => false,
    })?;
    step_before(&items[..edit])
}

/// The plan step under way at the end of `before` (the items before a
/// call): [`step_of_edit`]'s answer for any call, an annotation of a
/// binary too.
pub fn step_before(before: &[Item]) -> Option<String> {
    let from_call = before.iter().rev().find_map(|item| match item {
        Item::Tool(call) => call.output.lines().find_map(|line| {
            let (n, text) = line.trim().strip_prefix("[>] ")?.split_once(' ')?;
            Some((n.parse::<usize>().ok()?, text.to_string()))
        }),
        _ => None,
    });
    let (n, text) = match from_call {
        Some(step) => step,
        None => {
            let entries = before.iter().rev().find_map(|item| match item {
                Item::Plan { entries, .. } => Some(entries),
                _ => None,
            })?;
            let (ix, entry) = entries
                .iter()
                .enumerate()
                .find(|(_, entry)| entry.status == PlanStatus::InProgress)
                .or_else(|| entries.iter().enumerate().find(|(_, entry)| entry.status == PlanStatus::Pending))?;
            (ix + 1, entry.text.clone())
        }
    };
    let mut text = text.trim().trim_end_matches('.').to_string();
    if let Some(first) = text.get(..1)
        && text.get(1..2).is_none_or(|second| second.chars().all(char::is_lowercase))
    {
        text = first.to_lowercase() + &text[1..];
    }
    Some(format!("step {n}: {text}"))
}

/// A test or check an agent ran, and how it went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// "cargo test".
    pub command: String,
    pub passed: bool,
    /// "34 passed", "no warnings", "2 failed".
    pub result: String,
}

/// The last run of each test or check command in a task's transcript.
pub fn checks(items: &[Item]) -> Vec<Check> {
    const WORDS: &[&str] = &["test", "clippy", "check", "lint", "build", "pytest", "jest", "vitest", "tsc", "eslint"];
    let mut found: Vec<Check> = Vec::new();
    for item in items {
        let Item::Tool(call) = item else { continue };
        if call.kind != ToolKind::Execute || !matches!(call.status, ToolStatus::Done | ToolStatus::Failed) {
            continue;
        }
        // The title is the command line, shown with its prompt ("$ cargo test").
        let words: Vec<&str> = call.title.split_whitespace().filter(|word| *word != "$" && !word.starts_with('-')).collect();
        if !words.iter().any(|word| WORDS.contains(&word.trim_matches(['"', '\'']))) {
            continue;
        }
        let command = words.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let passed = call.status == ToolStatus::Done && !failed_in(&call.output);
        let result = outcome(&command, &call.output, passed);
        found.retain(|check| check.command != command);
        found.push(Check { command, passed, result });
    }
    found
}

/// Whether a test run's output says something failed even though the
/// command finished.
fn failed_in(output: &str) -> bool {
    count_of(output, "failed").is_some_and(|n| n > 0) || output.contains("error[")
}

/// How many tests `word` ("passed", "failed") in a run's output. cargo
/// prints one "test result:" line per test binary (and one for doc tests,
/// often "0 passed", last), so those lines are added up; other runners'
/// summaries ("34 passed in 0.52s") count by their last match.
fn count_of(output: &str, word: &str) -> Option<usize> {
    let results: Vec<&str> = output.lines().filter(|line| line.contains("test result:")).collect();
    if !results.is_empty() {
        return results.iter().map(|line| count_before(line, word)).sum();
    }
    count_before(output, word)
}

/// The number just before `word` in `output` ("34 passed"), last match.
fn count_before(output: &str, word: &str) -> Option<usize> {
    let mut last = None;
    for line in output.lines() {
        let tokens: Vec<&str> = line.split(|c: char| c.is_whitespace() || c == ';' || c == ',').filter(|token| !token.is_empty()).collect();
        for pair in tokens.windows(2) {
            if pair[1].trim_end_matches([';', ',', '.']) == word
                && let Ok(n) = pair[0].parse::<usize>()
            {
                last = Some(n);
            }
        }
    }
    last
}

/// What a check's output adds up to.
fn outcome(command: &str, output: &str, passed: bool) -> String {
    if let Some(failed) = count_of(output, "failed").filter(|n| *n > 0) {
        return format!("{failed} failed");
    }
    if let Some(n) = count_of(output, "passed") {
        return format!("{n} passed");
    }
    if command.contains("clippy") || command.contains("lint") {
        // Each warning starts "warning:"; cargo's "generated N warnings"
        // summary repeats them.
        let warnings = output.lines().filter(|line| line.trim_start().starts_with("warning") && !line.contains(" generated ")).count();
        return match warnings {
            0 => "no warnings".into(),
            1 => "1 warning".into(),
            n => format!("{n} warnings"),
        };
    }
    if passed { "passed".into() } else { "failed".into() }
}

/// The points of a task's last answer: its list items when it has a list,
/// else its sentences, at most five.
pub fn what_changed(answer: &str) -> Vec<String> {
    let items: Vec<String> = answer
        .lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).or_else(|| line.strip_prefix("• ")))
        .map(|line| line.replace("**", "").replace('`', ""))
        .collect();
    let points = if items.is_empty() {
        answer
            .replace('\n', " ")
            .split_inclusive(". ")
            .map(|sentence| sentence.trim().replace('`', "").replace("**", ""))
            .filter(|sentence| !sentence.is_empty())
            .collect()
    } else {
        items
    };
    points.into_iter().take(5).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_agents::{PlanEntry, ToolCall};

    fn tool(kind: ToolKind, title: &str, status: ToolStatus, output: &str, path: Option<&str>) -> Item {
        Item::Tool(ToolCall {
            id: title.into(),
            kind,
            title: title.into(),
            status,
            output: output.into(),
            locations: path.map(|path| vec![path.into()]).unwrap_or_default(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        })
    }

    fn plan(entries: &[(&str, PlanStatus)]) -> Item {
        Item::Plan {
            id: "plan".into(),
            entries: entries.iter().map(|(text, status)| PlanEntry { text: (*text).into(), status: *status }).collect(),
        }
    }

    #[test]
    fn an_edit_is_for_the_step_in_progress_then() {
        let items = vec![
            plan(&[("Read the pane code", PlanStatus::InProgress), ("Work out where a dragged tab lands", PlanStatus::Pending)]),
            plan(&[("Read the pane code", PlanStatus::Done), ("Work out where a dragged tab lands.", PlanStatus::InProgress)]),
            tool(ToolKind::Edit, "Edit drop_zones.rs", ToolStatus::Done, "", Some("src/drop_zones.rs")),
            plan(&[("Read the pane code", PlanStatus::Done), ("Work out where a dragged tab lands", PlanStatus::Done)]),
        ];
        let cwd = Path::new("/p");
        assert_eq!(
            step_of_edit(&items, cwd, Path::new("/p/src/drop_zones.rs")).as_deref(),
            Some("step 2: work out where a dragged tab lands")
        );
        assert_eq!(step_of_edit(&items, cwd, Path::new("/p/src/other.rs")), None);
    }

    #[test]
    fn the_step_is_the_one_under_way_when_the_file_was_written() {
        // The plan item is updated in place: by now every step is done.
        let items = vec![
            tool(
                ToolKind::Other,
                "plan",
                ToolStatus::Done,
                "[>] 1 Make tabs draggable\n[ ] 2 Work out where a dragged tab lands\n0/2 done",
                None,
            ),
            plan(&[("Make tabs draggable", PlanStatus::Done), ("Work out where a dragged tab lands", PlanStatus::Done)]),
            tool(ToolKind::Edit, "Write pane.rs", ToolStatus::Done, "", Some("src/pane.rs")),
            tool(
                ToolKind::Other,
                "plan",
                ToolStatus::Done,
                "[x] 1 Make tabs draggable\n[>] 2 Work out where a dragged tab lands\n1/2 done",
                None,
            ),
            tool(ToolKind::Edit, "Write drop_zones.rs", ToolStatus::Done, "", Some("src/drop_zones.rs")),
        ];
        let cwd = Path::new("/p");
        assert_eq!(step_of_edit(&items, cwd, Path::new("/p/src/pane.rs")).as_deref(), Some("step 1: make tabs draggable"));
        assert_eq!(
            step_of_edit(&items, cwd, Path::new("/p/src/drop_zones.rs")).as_deref(),
            Some("step 2: work out where a dragged tab lands")
        );
    }

    #[test]
    fn checks_keep_the_last_run_of_each_command() {
        let items = vec![
            tool(ToolKind::Execute, "cargo test", ToolStatus::Failed, "test result: FAILED. 30 passed; 4 failed", None),
            tool(ToolKind::Execute, "cargo clippy --all-targets", ToolStatus::Done, "    Finished dev", None),
            tool(ToolKind::Execute, "ls", ToolStatus::Done, "", None),
            tool(
                ToolKind::Execute,
                "$ cargo test -p dove-ui",
                ToolStatus::Done,
                "test result: ok. 27 passed; 0 failed\n\n     Running tests/drag.rs\ntest result: ok. 7 passed; 0 failed\n\n   Doc-tests dove_ui\ntest result: ok. 0 passed; 0 failed",
                None,
            ),
            tool(
                ToolKind::Execute,
                "cargo clippy",
                ToolStatus::Done,
                "warning: unused variable: `x`\nwarning: `dove-ui` (lib) generated 1 warning\n    Finished dev",
                None,
            ),
        ];
        assert_eq!(
            checks(&items),
            [
                Check { command: "cargo test".into(), passed: true, result: "34 passed".into() },
                Check { command: "cargo clippy".into(), passed: true, result: "1 warning".into() },
            ]
        );
    }

    #[test]
    fn what_changed_reads_a_list_or_sentences() {
        assert_eq!(
            what_changed("Done:\n- Dragging a tab shows **five** drop zones.\n- Esc cancels a drag.\n"),
            ["Dragging a tab shows five drop zones.", "Esc cancels a drag."]
        );
        assert_eq!(what_changed("Added `Config`. It sets the retries."), ["Added Config.", "It sets the retries."]);
    }
}
