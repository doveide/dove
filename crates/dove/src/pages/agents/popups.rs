//! The board's popovers: the ⋯ menus of a card and of a done card, what an
//! agent did (on hover), the files a request touches, what compacting
//! keeps, Clear's question, and what working with a teammate takes. Change
//! model opens the model picker.

use std::sync::Arc;

use dove_agents::ToolStatus;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentsPage, FileRow, Popup, board, card::Card};
use crate::{
    agents::AgentSession,
    kit::{Btn, Role, popover, ring, role_icon},
    panes::file_icon,
    theme::{Tokens, tokens, with_alpha},
};

/// One row of a menu.
struct Item {
    icon: IconName,
    label: SharedString,
    /// The key that does it ("Enter", "F2").
    keys: Option<&'static str>,
    /// What it touches ("2 files"), quiet after the label.
    note: Option<SharedString>,
    danger: bool,
    submenu: bool,
    run: Box<dyn Fn(&mut AgentsPage, Point<Pixels>, &mut Window, &mut Context<AgentsPage>)>,
}

impl Item {
    fn new(
        icon: IconName,
        label: impl Into<SharedString>,
        run: impl Fn(&mut AgentsPage, Point<Pixels>, &mut Window, &mut Context<AgentsPage>) + 'static,
    ) -> Self {
        Self { icon, label: label.into(), keys: None, note: None, danger: false, submenu: false, run: Box::new(run) }
    }

    fn keys(mut self, keys: &'static str) -> Self {
        self.keys = Some(keys);
        self
    }

    fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    fn submenu(mut self) -> Self {
        self.submenu = true;
        self
    }
}

/// A row, or the line between groups.
enum Row {
    Item(Item),
    Sep,
}

impl AgentsPage {
    pub(super) fn render_popup(&self, cards: &[Card], cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.popup.clone()?;
        let t = tokens(cx);
        let card_of = |session: &Entity<AgentSession>| cards.iter().find(|card| card.id == session.entity_id());
        let (anchor, width, body): (Point<Pixels>, f32, AnyElement) = match popup {
            Popup::CardMenu { session, anchor } => {
                let card = card_of(&session)?;
                (anchor, 248., self.card_menu(card, &t, cx))
            }
            Popup::DoneMenu { session, anchor } => {
                let card = card_of(&session)?;
                (anchor, 240., self.done_menu(card, &t, cx))
            }
            Popup::PastMenu { past, anchor } => (anchor, 240., self.past_menu(&past, &t, cx)),
            Popup::Agent { session, agent, anchor, .. } => (anchor, 310., self.agent_popover(&session, &agent, &t, cx)?),
            Popup::Files { session, request, files, anchor } => {
                let card = card_of(&session)?;
                (anchor, 330., self.files_popover(card, &request, &files, &t, cx)?)
            }
            Popup::Compact { session, anchor } => {
                let card = card_of(&session)?;
                (anchor, 320., self.compact_popover(card, &t, cx))
            }
            Popup::Clear { count, anchor } => (anchor, 290., self.clear_popover(count, &t, cx)),
            Popup::Teammate { anchor, focus } => (anchor, 340., self.teammate_popover(&focus, &t, cx)),
        };
        // Below the pointer, its right edge at the button the menu came from.
        let at = if matches!(self.popup, Some(Popup::Agent { .. })) {
            // Over the agent's line, just under the pointer.
            point(anchor.x - px(40.), anchor.y)
        } else {
            point(anchor.x - px(width - 16.), anchor.y + px(14.))
        };
        Some(
            deferred(
                anchored().position(at).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("agents-popup")
                        .occlude()
                        .w(px(width))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            this.over_popup = *hovered;
                            if !*hovered && matches!(this.popup, Some(Popup::Agent { .. })) {
                                this.popup = None;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.popup = None;
                            this.over_popup = false;
                            cx.notify();
                        }))
                        .child(body),
                ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// ⋯ on a card: "Everything for the task in one list".
    fn card_menu(&self, card: &Card, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = card.task.session.clone();
        let s = session.clone();
        let mut rows = vec![Row::Item(
            Item::new(IconName::PanelLeft, "Open", move |this, _, window, cx| this.open_task(s.clone(), window, cx)).keys("Enter"),
        )];
        let s = session.clone();
        rows.push(Row::Item(Item::new(IconName::FileText, "Open in Code", move |this, _, window, cx| {
            this.open_in_code(s.clone(), window, cx)
        })));
        rows.push(Row::Sep);
        let s = session.clone();
        if crate::tasks::paused(&session, cx).is_empty() {
            rows.push(Row::Item(Item::new(IconName::Pause, "Pause all agents", move |this, _, _, cx| this.pause(&s, cx))));
        } else {
            rows.push(Row::Item(Item::new(IconName::Play, "Resume agents", move |this, _, _, cx| this.resume(&s, cx))));
        }
        if !session.read(cx).models().1.is_empty() {
            let s = session.clone();
            rows.push(Row::Item(
                Item::new(IconName::Bot, "Change model", move |this, at, window, cx| this.pick_model(s.clone(), at, window, cx)).submenu(),
            ));
        }
        let s = session.clone();
        rows.push(Row::Item(
            Item::new(IconName::Pencil, "Rename", move |this, _, window, cx| this.start_rename(&s, window, cx)).keys("F2"),
        ));
        let s = session.clone();
        rows.push(Row::Item(Item::new(IconName::GitFork, "Branch into a new task", move |this, _, window, cx| {
            this.follow_up(&s, true, window, cx)
        })));
        rows.push(Row::Sep);
        let s = session.clone();
        rows.push(Row::Item(Item::new(IconName::Square, "Stop, keep changes", move |this, _, _, cx| this.stop_keep(&s, cx))));
        // Work on a branch of its own: merged into the branch it started
        // from, or thrown away with it (undoing its files would leave its
        // commits).
        if let Some(branch) = crate::tasks::branch::unmerged(&session, cx) {
            let s = session.clone();
            rows.push(Row::Item(Item::new(IconName::GitMerge, format!("Merge into {}", branch.base), move |this, _, window, cx| {
                this.merge_branch(&s, window, cx)
            })));
            let s = session.clone();
            rows.push(Row::Item(
                Item::new(IconName::Trash, format!("Discard {}", branch.branch), move |this, _, window, cx| {
                    this.discard_branch(&s, window, cx)
                })
                .danger(),
            ));
            return menu(rows, t, cx);
        }
        let s = session.clone();
        let mut undo =
            Item::new(IconName::Undo2, "Stop and undo changes", move |this, _, window, cx| this.undo_task(s.clone(), window, cx)).danger();
        let files = undo_files(&session, cx);
        if files > 0 {
            undo = undo.note(board::files_label(files));
        }
        rows.push(Row::Item(undo));
        menu(rows, t, cx)
    }

    /// ⋯ on a done card: follow it up, or undo it as one step.
    fn done_menu(&self, card: &Card, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = card.task.session.clone();
        let s = session.clone();
        let mut rows = vec![Row::Item(
            Item::new(IconName::PanelLeft, "Open", move |this, _, window, cx| this.open_task(s.clone(), window, cx)).keys("Enter"),
        )];
        if card.task.files > 0 || matches!(card.task.outcome, crate::tasks::Outcome::OnBranch { .. }) {
            let s = session.clone();
            rows.push(Row::Item(Item::new(IconName::GitCompare, "Show its changes", move |this, _, window, cx| {
                this.review(s.clone(), window, cx)
            })));
        }
        let s = session.clone();
        rows.push(Row::Item(Item::new(IconName::Reply, "Start a follow-up task", move |this, _, window, cx| {
            this.follow_up(&s, false, window, cx)
        })));
        let summary = card.clone();
        rows.push(Row::Item(Item::new(IconName::Copy, "Copy summary", move |this, _, _, cx| this.copy_summary(&summary, cx))));
        let branch = crate::tasks::branch::unmerged(&session, cx);
        if let Some(branch) = &branch {
            let s = session.clone();
            rows.push(Row::Item(Item::new(IconName::GitMerge, format!("Merge into {}", branch.base), move |this, _, window, cx| {
                this.merge_branch(&s, window, cx)
            })));
        }
        rows.push(Row::Sep);
        let id = card.id;
        rows.push(Row::Item(Item::new(IconName::X, "Remove from board", move |this, _, _, cx| this.remove_from_board(id, cx))));
        if let Some(branch) = branch {
            let s = session.clone();
            rows.push(Row::Item(
                Item::new(IconName::Trash, format!("Discard {}", branch.branch), move |this, _, window, cx| {
                    this.discard_branch(&s, window, cx)
                })
                .danger(),
            ));
            return menu(rows, t, cx);
        }
        // A task's branch merged or thrown away took its files with it.
        let files = if crate::tasks::branch::of(&session, cx).is_some() { 0 } else { undo_files(&session, cx) };
        if files > 0 && !matches!(card.task.outcome, crate::tasks::Outcome::Undone { .. }) {
            let s = session.clone();
            rows.push(Row::Item(
                Item::new(IconName::Undo2, "Undo this task", move |this, _, window, cx| this.undo_task(s.clone(), window, cx))
                    .danger()
                    .note(board::files_label(files)),
            ));
        }
        menu(rows, t, cx)
    }

    /// ⋯ on a task that ran before: what the done menu offers, its chat
    /// reopened only for what needs the task running (Copy summary and
    /// Remove from board don't).
    fn past_menu(&self, past: &super::history::Past, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let reopened = |past: &super::history::Past,
                        run: fn(&mut AgentsPage, Entity<AgentSession>, &mut Window, &mut Context<AgentsPage>)| {
            let past = past.clone();
            move |this: &mut AgentsPage, _: Point<Pixels>, window: &mut Window, cx: &mut Context<AgentsPage>| {
                this.popup = None;
                if let Some(session) = this.reopen(&past, window, cx) {
                    run(this, session, window, cx);
                }
            }
        };
        let mut rows = vec![Row::Item(
            Item::new(IconName::PanelLeft, "Open", reopened(past, |this, session, window, cx| this.open_task(session, window, cx)))
                .keys("Enter"),
        )];
        if past.outcome != crate::tasks::Outcome::Answered {
            rows.push(Row::Item(Item::new(
                IconName::GitCompare,
                "Show its changes",
                reopened(past, |this, session, window, cx| this.review(session, window, cx)),
            )));
        }
        let follow = past.clone();
        rows.push(Row::Item(Item::new(IconName::Reply, "Start a follow-up task", move |this, _, window, cx| {
            this.follow_up_past(&follow, window, cx)
        })));
        let summary = format!("{}\n{}\n", past.title, past.label());
        rows.push(Row::Item(Item::new(IconName::Copy, "Copy summary", move |this, _, _, cx| {
            this.popup = None;
            cx.write_to_clipboard(ClipboardItem::new_string(summary.clone()));
            cx.notify();
        })));
        rows.push(Row::Sep);
        let id = past.id.clone();
        rows.push(Row::Item(Item::new(IconName::X, "Remove from board", move |this, _, _, cx| {
            this.popup = None;
            this.cleared_past.insert(id.clone());
            cx.notify();
        })));
        menu(rows, t, cx)
    }

    /// What an agent is doing, its last steps, and a way into its chat.
    fn agent_popover(&self, session: &Entity<AgentSession>, agent: &Arc<str>, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = session.read(cx);
        let worker = s.subagents().iter().find(|worker| worker.id == *agent)?;
        let role = Role::of_agent(worker.agent.as_deref().unwrap_or("worker"));
        let activity = worker.activity.as_deref().map(crate::panes::agent::flock::humanize_activity).unwrap_or_default();
        let doing = activity.split_whitespace().next().unwrap_or(match worker.status {
            dove_agents::Status::Working => "working",
            dove_agents::Status::NeedsYou => "needs you",
            dove_agents::Status::Failed(_) => "failed",
            dove_agents::Status::Done | dove_agents::Status::Exited => "done",
            _ => "waiting",
        });
        let minutes =
            s.subagent_span(agent).map(|(start, end)| end.unwrap_or_else(std::time::Instant::now).duration_since(start).as_secs() / 60);
        let cost = worker.usage.cost_usd;
        let context = worker.usage.context_used.unwrap_or(0.);
        let model = worker.model.clone();
        let task = worker.task.lines().next().unwrap_or_default().trim().to_string();
        let steps: Vec<(bool, SharedString, String)> = s
            .worker_session(agent)
            .map(|worker| {
                let activity = worker.read(cx).work().activity();
                activity
                    .iter()
                    .rev()
                    // Handing the work back is how it ended, not a step.
                    .filter(|step| step.status.is_some() && !step.title.starts_with("yield"))
                    .take(4)
                    .map(|step| {
                        let running = matches!(step.status, Some(ToolStatus::Running | ToolStatus::Pending));
                        let ago = step.time.elapsed().unwrap_or_default();
                        (running, step.title.clone(), crate::tasks::age(ago, false))
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect()
            })
            .unwrap_or_default();
        let mut foot = Vec::new();
        if let Some(minutes) = minutes {
            foot.push(format!("{minutes} min"));
        }
        if let Some(cost) = cost {
            foot.push(crate::display_fmt::format_cost(cost));
        }
        let pause = session.clone();
        let chat = session.clone();
        let pause_name = agent.clone();
        let chat_name = agent.clone();
        let running = crate::agents::is_running(&worker.status);
        Some(
            popover(t)
                .gap(px(10.))
                .py(px(12.))
                .px(px(14.))
                .child(
                    div()
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(7.))
                        .child(role_icon(role, 13., t))
                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(role.label()))
                        .when_some(model, |this, model| {
                            let logo = crate::chrome::provider_logo::logo(&model, None);
                            this.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .when_some(logo, |this, logo| {
                                        this.child(svg().flex_none().path(logo).size(px(12.)).text_color(t.text_muted))
                                    })
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(board::model_label(&model))),
                            )
                        })
                        .child(div().flex_1())
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(doing.to_string())),
                )
                .when(!task.is_empty(), |this| this.child(div().text_size(px(12.5)).text_color(t.text_secondary).child(task)))
                .when(!steps.is_empty(), |this| {
                    this.child(div().flex().flex_col().w_full().gap(px(6.)).pt(px(8.)).border_t_1().border_color(t.border_subtle).children(
                        steps.into_iter().map(|(running, title, ago)| {
                            div()
                                .flex()
                                .w_full()
                                .items_center()
                                .gap(px(7.))
                                .child(if running {
                                    crate::kit::spinner(13., t.text_secondary).into_any_element()
                                } else {
                                    Icon::new(IconName::Check).size(px(14.)).text_color(t.green).into_any_element()
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(if running { t.text } else { t.text_secondary })
                                        .child(title),
                                )
                                .child(div().text_size(px(11.5)).text_color(t.text_faint).child(ago))
                        }),
                    ))
                })
                .child(
                    div()
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .when(!foot.is_empty(), |this| {
                            this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(foot.join(" · ")))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(ring(12., 1.75, context, if context >= board::almost_full() { t.yellow } else { t.text }, t))
                                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(board::percent(context))),
                        )
                        .child(div().flex_1())
                        .when(running, |this| {
                            this.child(
                                Btn::new("pause-agent", "Pause")
                                    .on_click(cx.listener(move |this, _, _, cx| this.pause_agent(&pause, pause_name.clone(), cx))),
                            )
                        })
                        .child(Btn::new("open-chat", "Open chat").primary().on_click(
                            cx.listener(move |this, _, window, cx| this.open_agent_chat(chat.clone(), chat_name.clone(), window, cx)),
                        )),
                )
                .into_any_element(),
        )
    }

    /// See files: exactly what a request touches, before allowing it.
    fn files_popover(&self, card: &Card, request: &Arc<str>, files: &[FileRow], t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pending = card.pending.as_ref().filter(|pending| &pending.id == request)?;
        let verb = pending.ask.line.split_once(" wants to ").and_then(|(_, rest)| rest.split_whitespace().next()).unwrap_or("change");
        let title = format!("{} wants to {verb} {}", pending.who, board::files_label(files.len()));
        let cwd = card.task.session.read(cx).cwd().to_path_buf();
        let rows = files.iter().map(|file| {
            let shown = file.path.strip_prefix(&cwd).unwrap_or(&file.path);
            let name = shown.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let dir = shown.parent().and_then(|dir| dir.file_name()).map(|dir| format!("{}/", dir.to_string_lossy()));
            div()
                .flex()
                .w_full()
                .h(px(24.))
                .items_center()
                .gap(px(7.))
                .child(file_icon(&file.path, t.text_muted, t).size(px(14.)))
                .when_some(dir, |this, dir| this.child(div().text_size(px(12.)).text_color(t.text_muted).child(dir)))
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(name))
                .when_some(file.bytes, |this, bytes| {
                    this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(board::size_label(bytes)))
                })
        });
        let (allow, deny) = (card.task.session.clone(), card.task.session.clone());
        let (allow_id, deny_id) = (request.clone(), request.clone());
        let who = pending.who.clone();
        let verb_label = {
            let mut chars = verb.chars();
            chars.next().map(|c| c.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
        };
        Some(
            popover(t)
                .gap(px(10.))
                .py(px(12.))
                .px(px(14.))
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                .child(div().flex().flex_col().w_full().children(rows))
                .when_some(pending.note.clone(), |this, note| {
                    this.child(
                        div()
                            .flex()
                            .w_full()
                            .gap(px(7.))
                            .py(px(7.))
                            .px(px(9.))
                            .rounded(px(7.))
                            .bg(with_alpha(t.purple, 0x14))
                            .child(role_icon(Role::Ai, 13., t))
                            .child(div().flex_1().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(note)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Can be undone"))
                        .child(div().flex_1())
                        .when(pending.deny.is_some(), |this| {
                            this.child(
                                Btn::new("files-deny", "Deny")
                                    .on_click(cx.listener(move |this, _, window, cx| this.deny(&deny, &deny_id, who.clone(), window, cx))),
                            )
                        })
                        .when(pending.allow.is_some(), |this| {
                            this.child(
                                Btn::new("files-allow", format!("Allow {}", verb_label.to_lowercase()))
                                    .primary()
                                    .on_click(cx.listener(move |this, _, _, cx| this.allow(&allow, &allow_id, cx))),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    /// Compact: how full it is now, about how full after, what stays.
    fn compact_popover(&self, card: &Card, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = card.task.session.clone();
        let s = session.read(cx);
        let usage = s.usage();
        let now = card.task.context;
        let system = usage.context_breakdown.map_or(0, |parts| parts.system);
        let keep = dove_agent::session::compaction::CompactionSettings::default().keep_recent_tokens;
        // The window as the runtime gave it, else as the tokens in use and
        // the share they fill tell it.
        let window = usage.context_window.or_else(|| {
            let tokens = usage.context_tokens?;
            let used = usage.context_used.filter(|used| *used > 0.)?;
            Some((tokens as f32 / used).round() as u64)
        });
        let after = board::after_compacting(system, keep, window.unwrap_or(0), now);
        // What the summary replaces: every message and call but the latest
        // prompt.
        let last_prompt = s.items().iter().rposition(|item| matches!(item, dove_agents::Item::User { .. }));
        let older = s
            .items()
            .iter()
            .enumerate()
            .filter(|(ix, item)| Some(*ix) != last_prompt && !matches!(item, dove_agents::Item::Notice { .. }))
            .count();
        let full = now >= board::almost_full();
        let compact = session.clone();
        popover(t)
            .gap(px(10.))
            .py(px(12.))
            .px(px(14.))
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Make room in this task"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(ring(16., 2., now, if full { t.yellow } else { t.text }, t))
                    .child(div().text_size(px(12.5)).text_color(if full { t.yellow } else { t.text }).child(board::percent(now)))
                    .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_muted))
                    .child(ring(16., 2., after, t.text, t))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(format!("about {}", board::percent(after)))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(5.))
                    .child(
                        div().flex().gap(px(7.)).child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green)).child(
                            div()
                                .flex_1()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(t.text_secondary)
                                .child("Kept as is: the plan, the files, your decisions"),
                        ),
                    )
                    .child(div().flex().gap(px(7.)).child(role_icon(Role::Ai, 13., t)).child(
                        div().flex_1().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(format!(
                            "Summarised: {older} older {} and tool output",
                            if older == 1 { "message" } else { "messages" }
                        )),
                    )),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1())
                    .child(Btn::new("compact-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.popup = None;
                        cx.notify();
                    })))
                    .child(
                        Btn::new("compact-go", "Compact").primary().on_click(cx.listener(move |this, _, _, cx| this.compact(&compact, cx))),
                    ),
            )
            .into_any_element()
    }

    /// Clear: today's done tasks leave the board.
    fn clear_popover(&self, count: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        popover(t)
            .gap(px(10.))
            .py(px(12.))
            .px(px(14.))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(format!("Clear {count} done {} from the board?", if count == 1 { "task" } else { "tasks" })),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(t.text_secondary)
                    .child("They stay in search, and their changes stay in your files."),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1())
                    .child(Btn::new("clear-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.popup = None;
                        cx.notify();
                    })))
                    .child(Btn::new("clear-go", "Clear").primary().on_click(cx.listener(|this, _, _, cx| this.clear_done(cx)))),
            )
            .into_any_element()
    }

    /// Work with a teammate: what Live Share does, what each of the two
    /// does, and its Start and Join.
    fn teammate_popover(&self, focus: &FocusHandle, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let line = |text: &'static str| div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(text);
        let step = |icon: IconName, text: &'static str| {
            div()
                .flex()
                .gap(px(7.))
                .child(Icon::new(icon).size(px(14.)).mt(px(2.)).text_color(t.text_muted))
                .child(line(text).flex_1().min_w_0())
        };
        popover(t)
            .track_focus(focus)
            .tab_group()
            .tab_stop(false)
            .gap(px(10.))
            .py(px(12.))
            .px(px(14.))
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Work with a teammate"))
            .child(line(
                "Live Share connects your dove to a teammate's. You see each other's changes in this repository, and your agents can message \
                 each other.",
            ))
            .child(step(IconName::Users, "One of you starts it and sends the other the link, then lets them in."))
            .child(step(IconName::Link, "The other opens their own clone of the same repository, then joins with the link."))
            .child(
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1())
                    .child(Btn::new("teammate-join", "Join Live Share…").on_click(cx.listener(|this, _, window, cx| {
                        this.popup = None;
                        this.focus_handle.focus(window, cx);
                        cx.notify();
                        crate::live_share::open_join(cx);
                    })))
                    .child(Btn::new("teammate-start", "Start Live Share").primary().on_click(cx.listener(|this, _, window, cx| {
                        this.popup = None;
                        this.focus_handle.focus(window, cx);
                        cx.notify();
                        crate::live_share::start(None, cx);
                    }))),
            )
            .into_any_element()
    }
}

/// A menu of `rows`: 26 px items with an icon, a label and their key.
fn menu(rows: Vec<Row>, t: &Tokens, cx: &mut Context<AgentsPage>) -> AnyElement {
    let mut list = popover(t).gap(px(1.)).p(px(5.));
    for (ix, row) in rows.into_iter().enumerate() {
        match row {
            Row::Sep => list = list.child(div().w_full().py(px(4.)).px(px(6.)).child(div().w_full().h(px(1.)).bg(t.surface_active))),
            Row::Item(item) => {
                let color = if item.danger { t.red } else { t.text };
                let run = item.run;
                list = list.child(
                    div()
                        .id(("menu-item", ix))
                        .flex()
                        .w_full()
                        .h(px(26.))
                        .items_center()
                        .gap(px(9.))
                        .px(px(9.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .child(Icon::new(item.icon).size(px(14.)).text_color(if item.danger { t.red } else { t.text_secondary }))
                        .child(div().text_size(px(12.5)).text_color(color).whitespace_nowrap().child(item.label))
                        .when_some(item.note, |this, note| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(note)))
                        .child(div().flex_1())
                        .when_some(item.keys, |this, keys| {
                            this.child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(keys))
                        })
                        .when(item.submenu, |this| this.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)))
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            let at = event.position();
                            (run)(this, at, window, cx);
                        })),
                );
            }
        }
    }
    list.into_any_element()
}

/// The files undoing `session`'s task would put back: every one it or its
/// agents changed.
fn undo_files(session: &Entity<AgentSession>, cx: &App) -> usize {
    let session = session.read(cx);
    let edits = crate::changes::edits::session_edits(session.items(), session.worker_edits());
    crate::changes::edits::folded_edits(&edits, session.cwd()).len()
}
