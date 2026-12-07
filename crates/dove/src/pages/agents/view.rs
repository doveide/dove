//! The board around the cards: its header with the search, the banner
//! when AI can't be reached, the four columns, the composer at the bottom
//! and the open task's column.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, input::Input};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentsPage, OpenTask, Popup, TASK_WIDTH, board::{self, Day}, card::Card};
use crate::{
    kit::{Btn, IconBtn, section_label},
    tasks::{self, Column},
    theme::tokens,
};

impl AgentsPage {
    /// "Tasks | Flows  in dove · 5 agents working" and the search.
    /// `total` tasks, `found` of them by the search.
    pub(super) fn render_header(&self, total: usize, found: usize, loading: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let project = self.deps.project.read(cx).name();
        let (working, needs) = tasks::counts(cx);
        let state = if loading {
            "loading tasks".to_string()
        } else if total == 0 {
            "no tasks yet".to_string()
        } else if working > 0 {
            format!("{working} {} working", if working == 1 { "agent" } else { "agents" })
        } else if needs > 0 {
            format!("{needs} {} you", if needs == 1 { "needs" } else { "need" })
        } else {
            "no agents working".to_string()
        };
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let searching = !self.query.trim().is_empty();
        let count = if loading {
            "…".to_string()
        } else if searching {
            format!("{found} of {total}")
        } else {
            total.to_string()
        };
        let search = div()
            .id("task-search")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(7.))
            .w(px(240.))
            .h(px(28.))
            .pl(px(10.))
            .pr(px(if searching { 8. } else { 10. }))
            .rounded(px(7.))
            .map(|this| {
                if focused {
                    this.bg(t.veil(0x12)).border(px(1.5)).border_color(t.blue)
                } else {
                    this.bg(t.veil(0x0d)).border_1().border_color(t.veil(0x14))
                }
            })
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
            .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5))))
            .child(div().flex_none().text_size(px(11.5)).text_color(if searching { t.text_muted } else { t.text_faint }).child(count))
            .when(searching, |this| {
                this.child(
                    IconBtn::new("clear-search", IconName::X)
                        .size(16., 16.)
                        .radius(4.)
                        .color(t.text_muted)
                        .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx))),
                )
            });
        div()
            .flex()
            .flex_none()
            .w_full()
            .h(px(52.))
            .items_center()
            .gap(px(10.))
            .pl(px(18.))
            .pr(px(16.))
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(
                // Tasks is this board; Flows opens where flows are edited.
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(8.))
                    .bg(t.veil(0x0f))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(24.))
                            .px(px(12.))
                            .rounded(px(6.))
                            .bg(t.veil(0x24))
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Tasks"),
                    )
                    .child(
                        div()
                            .id("show-flows")
                            .flex()
                            .items_center()
                            .h(px(24.))
                            .px(px(12.))
                            .rounded(px(6.))
                            .text_size(px(13.))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|this| this.bg(t.veil(0x0d)))
                            .on_click(|_, window, cx| crate::panes::agents_panel::flow_pick::open_flows(window, cx))
                            .child("Flows"),
                    ),
            )
            .child(div().text_size(px(12.5)).text_color(t.text_muted).whitespace_nowrap().child(format!("in {project} · {state}")))
            .child(div().flex_1())
            .child(search)
            .into_any_element()
    }

    /// "You've reached your $50 budget for this month": while the budget
    /// set in Settings pauses agents ([`tasks::budget`]), how to keep
    /// going: raise it, run on a model on this computer, or pick a model
    /// to go on with.
    fn render_budget_banner(&self, cards: &[Card], cx: &mut Context<Self>) -> Option<AnyElement> {
        if !tasks::budget::pausing(cx) {
            return None;
        }
        let t = tokens(cx);
        let held: Vec<Entity<crate::agents::AgentSession>> =
            cards.iter().filter(|card| matches!(card.stall, Some((board::Stall::Budget, _)))).map(|card| card.task.session.clone()).collect();
        // A model on this computer, from a held task's list, else the
        // first local one the model list has.
        let local: Option<std::sync::Arc<str>> = held
            .iter()
            .find_map(|session| {
                let models = session.read(cx).models().1;
                models.iter().find(|info| info.provider.as_deref().is_some_and(crate::ai::is_local_provider)).map(|info| info.id.clone())
            })
            .or_else(|| tasks::model_choices(cx).into_iter().find(|choice| crate::ai::is_local_provider(&choice.provider)).map(|choice| choice.id));
        let spend = crate::ai::month_spend(cx).unwrap_or(0.);
        let title = match crate::ai::budget(cx).filter(|budget| spend >= *budget) {
            Some(budget) => format!("You've reached your {} budget for this month", board::dollars(budget)),
            None => "You've reached your budget for this month".to_string(),
        };
        let first = held.first().cloned();
        Some(
            div()
                .flex()
                .flex_none()
                .w_full()
                .items_center()
                .gap(px(10.))
                .py(px(10.))
                .px(px(18.))
                .bg(crate::theme::with_alpha(t.yellow, 0x14))
                .border_b_1()
                .border_color(t.veil(0x0f))
                // The design's lucide history has no asset; the clock, as
                // the usage limit's banner.
                .child(Icon::new(IconName::Clock).size(px(15.)).text_color(t.yellow))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .child("You set it in Settings. Agents are paused until you raise it, switch to a local model, or the month ends."),
                        ),
                )
                .child(div().flex_1())
                .child(Btn::new("raise-budget", "Raise the budget").primary().on_click(|_, window, cx| {
                    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
                    window.defer(cx, move |window, cx| {
                        workspace.update(cx, |workspace, cx| workspace.open_settings_at(crate::settings::registry::Page::Ai, Some("ai.spend"), window, cx));
                    });
                }))
                .when_some(local, |this, local| {
                    let held = held.clone();
                    this.child(Btn::new("use-local", "Use a local model").on_click(move |_, _, cx| {
                        // New tasks run on it too; the held ones switch to
                        // it, and the budget lets them go on (it is free).
                        tasks::use_model(local.clone(), cx);
                        for session in &held {
                            session.update(cx, |session, cx| session.set_model(local.clone(), cx));
                        }
                    }))
                })
                .when_some(first, |this, session| {
                    this.child(
                        div()
                            .id("pick-cheaper")
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|this| this.text_color(t.text))
                            .child("Pick a cheaper model")
                            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                this.popup = Some(Popup::Models { session: session.clone(), anchor: event.position() });
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    /// "Can't reach Anthropic": agents retrying a provider that doesn't
    /// answer pause, and go on by themselves once it does. A usage limit
    /// says which, when it lifts, and the ways to keep going. The budget's
    /// banner comes first.
    pub(super) fn render_banner(&self, cards: &[Card], cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(banner) = self.render_budget_banner(cards, cx) {
            return Some(banner);
        }
        let t = tokens(cx);
        let mut waiting = 0;
        let mut notice = None;
        let mut model = None;
        let mut retrying = Vec::new();
        // Any of them stopped by a usage limit rather than the network.
        let mut limited = false;
        for card in cards {
            let Some((stall, text)) = &card.stall else { continue };
            // The agents on a working task wait on the provider; a task
            // that needs you waits on you first.
            if card.task.column == Column::Working {
                waiting += card.task.agents_on_it();
            }
            notice.get_or_insert(text.as_str());
            model = model.or_else(|| card.task.session.read(cx).models().0.clone());
            limited |= *stall == board::Stall::Limit;
            retrying.push(card.task.session.clone());
        }
        let notice = notice?;
        let waiting = if waiting == 0 { retrying.len() } else { waiting };
        let retry = board::wait_label(board::retrying(notice)?);
        let session = retrying.first()?.clone();
        let provider = model.as_deref().map_or("the AI provider", board::provider_name);
        let models = session.read(cx).models().1.to_vec();
        // The current model by the name its list gives it.
        let name = models
            .iter()
            .find(|info| board::same_model(&info.id, model.as_deref().unwrap_or_default()))
            .map(|info| info.name.to_string())
            .or_else(|| model.as_deref().map(board::model_label))
            .unwrap_or_else(|| provider.to_string());
        let (title, line, icon, link) = if limited {
            let line = match board::resets_in(notice) {
                Some(when) => format!("Resets in {when}. Agents are paused until you pick a way to continue."),
                None => format!("{waiting} {} paused. Retrying in {retry}, or pick a way to continue.", if waiting == 1 { "agent is" } else { "agents are" }),
            };
            (
                format!("You've reached {} limit for {name}", board::limit_period(notice)),
                line,
                IconName::Clock,
                model.as_deref().and_then(board::billing_page).map(|url| ("Raise the limit", url)),
            )
        } else {
            let line = format!(
                "{waiting} {} paused and will continue on {}. Retrying in {retry}.",
                if waiting == 1 { "agent is" } else { "agents are" },
                if waiting == 1 { "its own" } else { "their own" },
            );
            (format!("Can't reach {provider}"), line, IconName::Globe, model.as_deref().and_then(board::status_page).map(|url| ("Status page", url)))
        };
        // Out of a limit: another model of the same provider, and a local
        // one, when the list has them.
        let (sibling, local_model) = if limited { board::limit_choices(&models, model.as_deref().unwrap_or_default()) } else { (None, None) };
        let (sibling, local_model) = (sibling.cloned(), local_model.cloned());
        let choices = sibling.is_some() || local_model.is_some();
        let switch_to = |label: String, key: &'static str, primary: bool, to: std::sync::Arc<str>, retrying: Vec<Entity<crate::agents::AgentSession>>| {
            Btn::new(key, label).when(primary, Btn::primary).on_click(move |_, _, cx| {
                for session in &retrying {
                    session.update(cx, |session, cx| {
                        session.set_model(to.clone(), cx);
                        session.retry_now(cx);
                    });
                }
            })
        };
        Some(
            div()
                .flex()
                .flex_none()
                .w_full()
                .items_center()
                .gap(px(10.))
                .py(px(10.))
                .px(px(18.))
                .bg(crate::theme::with_alpha(t.yellow, 0x14))
                .border_b_1()
                .border_color(t.veil(0x0f))
                .child(Icon::new(icon).size(px(15.)).text_color(t.yellow))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(line)),
                )
                .child(div().flex_1())
                .when_some(sibling, |this, sibling| {
                    this.child(switch_to(format!("Switch to {}", sibling.name), "switch-to", true, sibling.id.clone(), retrying.clone()))
                })
                .when_some(local_model, |this, local| this.child(switch_to("Use a local model".into(), "use-local", false, local.id.clone(), retrying.clone())))
                .when(!limited, |this| {
                    let retrying = retrying.clone();
                    this.child(Btn::new("retry-now", "Retry now").on_click(move |_, _, cx| {
                        for session in &retrying {
                            session.update(cx, |session, cx| session.retry_now(cx));
                        }
                    }))
                })
                .when(!limited || !choices, |this| {
                    this.child(Btn::new("switch-model", "Switch model").on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.popup = Some(Popup::Models { session: session.clone(), anchor: event.position() });
                        cx.notify();
                    })))
                })
                .when_some(link, |this, (label, url)| {
                    this.child(
                        div()
                            .id("provider-page")
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(|this| this.text_color(t.text_secondary))
                            .child(label)
                            .on_click(move |_, _, cx| cx.open_url(url)),
                    )
                })
                .into_any_element(),
        )
    }

    /// The four columns.
    pub(super) fn render_columns(
        &self,
        cards: &[Card],
        columns: &[Vec<usize>; 4],
        past: &[(usize, Day)],
        earlier: usize,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let searching = !self.query.trim().is_empty();
        let open = self.open.is_some();
        let mut row = div().flex().flex_1().min_h_0().w_full().gap(px(12.)).pt(px(14.)).px(px(16.)).pb(px(16.));
        for (ix, column) in Column::ALL.into_iter().enumerate() {
            let shown: Vec<&Card> = columns[ix].iter().map(|ix| &cards[*ix]).collect();
            let done = column == Column::Done;
            let count = shown.len() + if done { past.len() } else { 0 };
            let body = if done {
                self.render_done_column(&shown, past, earlier, searching, cx)
            } else {
                let mut body = div().flex().flex_col().gap(px(8.));
                if shown.is_empty() && searching {
                    body = body.child(no_matches(cx));
                }
                for card in shown.iter() {
                    body = body.child(self.render_card(card, cx));
                }
                body
            };
            row = row.child(
                div()
                    .id(("column", ix))
                    .flex()
                    .flex_col()
                    .h_full()
                    .gap(px(8.))
                    .map(|this| if done && open { this.flex_none().w(px(210.)) } else { this.flex_1().min_w_0() })
                    .child(self.render_column_head(column, count, searching, cx))
                    .child(div().id(("column-cards", ix)).flex_1().min_h_0().overflow_y_scroll().child(body)),
            );
        }
        row.into_any_element()
    }

    fn render_column_head(&self, column: Column, count: usize, searching: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let mark = match column {
            Column::NeedsYou => div().size(px(8.)).rounded_full().bg(t.yellow).into_any_element(),
            Column::Working => Icon::new(IconName::LoaderCircle).size(px(13.)).text_color(t.text_secondary).into_any_element(),
            Column::ReadyToReview => Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green).into_any_element(),
            Column::Done => Icon::new(IconName::Check).size(px(14.)).text_color(t.text_secondary).into_any_element(),
        };
        let label = if column == Column::Done { "Done today" } else { column.label() };
        let link = (column == Column::Done && !searching).then(|| {
            if self.show_earlier {
                link("show-less", "Show less", &t).on_click(cx.listener(|this, _, _, cx| {
                    this.show_earlier = false;
                    cx.notify();
                }))
            } else {
                let today = count;
                link("clear-done", "Clear", &t).when(today > 0, |this| {
                    this.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.popup = Some(Popup::Clear { count: today, anchor: event.position() });
                        cx.notify();
                    }))
                })
            }
        });
        div()
            .flex()
            .flex_none()
            .w_full()
            .h(px(28.))
            .items_center()
            .gap(px(7.))
            .px(px(4.))
            .child(mark)
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).whitespace_nowrap().child(label))
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(count.to_string()))
            .child(div().flex_1())
            .when_some(link.filter(|_| column != Column::Done || count > 0 || self.show_earlier), |this, link| this.child(link))
    }

    /// Done today, then (with the history open) the days before, and the
    /// way to them.
    fn render_done_column(&self, shown: &[&Card], past: &[(usize, Day)], earlier: usize, searching: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        // Live and past tasks together: by day, the latest first.
        let mut items: Vec<(i64, Day, Option<&Card>, Option<usize>)> = shown
            .iter()
            .map(|card| (card.finished.duration_since(std::time::UNIX_EPOCH).map_or(0, |at| at.as_millis() as i64), card.day, Some(*card), None))
            .chain(past.iter().map(|(ix, day)| (self.past[*ix].updated_at, *day, None, Some(*ix))))
            .collect();
        items.sort_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)));
        // With the history open, the days head their groups.
        let grouped = self.show_earlier && !searching;
        let mut body = div().flex().flex_col().gap(px(8.));
        let mut day = None;
        for (_, item_day, card, past) in items {
            if grouped && day != Some(item_day) {
                day = Some(item_day);
                body = body.child(div().pt(px(6.)).px(px(4.)).child(section_label(item_day.label(), t.text_muted)));
            }
            body = match (card, past) {
                (Some(card), _) => body.child(self.render_done(card, grouped, cx)),
                (None, Some(ix)) => body.child(self.render_past(&self.past[ix], item_day, grouped, cx)),
                (None, None) => body,
            };
        }
        if !grouped && !searching && earlier > 0 {
            body = body.child(
                div().flex().w_full().py(px(6.)).px(px(10.)).child(
                    link("show-earlier", format!("Show {earlier} earlier {}", if earlier == 1 { "task" } else { "tasks" }), &t).on_click(cx.listener(|this, _, _, cx| {
                        this.show_earlier = true;
                        cx.notify();
                    })),
                ),
            );
        }
        body
    }

    /// The composer that starts a task.
    pub(super) fn render_dock(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        // What the next task carries in from the one it branches off or
        // follows up.
        let carry = self.carry.as_ref().map(|(title, branch)| {
            let (icon, what) = if *branch { (IconName::GitBranch, "Branches off") } else { (IconName::CornerDownRight, "Follows up") };
            div()
                .flex()
                .w_full()
                .items_center()
                .gap(px(6.))
                .pb(px(6.))
                .px(px(4.))
                .child(Icon::new(icon).size(px(13.)).text_color(t.text_muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.text_secondary)
                        .child(format!("{what} “{title}” · carries its brief and a summary")),
                )
                .child(IconBtn::new("drop-carry", IconName::X).size(20., 12.).tooltip("Start on its own").on_click(cx.listener(|this, _, _, cx| this.drop_carry(cx))))
        });
        div()
            .flex()
            .flex_none()
            .w_full()
            .justify_center()
            .pt(px(0.))
            .px(px(16.))
            .pb(px(14.))
            .child(div().flex().flex_col().w(px(760.)).max_w_full().children(carry).child(self.new_task.clone()))
            .into_any_element()
    }

    /// The open task: its title, Open in Code, close, and its view.
    pub(super) fn render_task_column(&self, open: &OpenTask, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let title = tasks::title(open.session.read(cx));
        let session = open.session.clone();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(TASK_WIDTH))
            .h_full()
            .bg(t.chrome_bg)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w_full()
                    .h(px(44.))
                    .items_center()
                    .gap(px(6.))
                    .pl(px(14.))
                    .pr(px(8.))
                    .border_b_1()
                    .border_color(t.veil(0x0f))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                    .child(Btn::new("open-in-code", "Open in Code").icon(IconName::FileText).on_click(cx.listener(move |this, _, window, cx| {
                        this.open_in_code(session.clone(), window, cx)
                    })))
                    .child(
                        IconBtn::new("close-task", IconName::X)
                            .size(26., 16.)
                            .tooltip("Close")
                            .on_click(cx.listener(|this, _, window, cx| this.close_task(window, cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(open.view.clone()))
            .into_any_element()
    }
}

/// "No matches" in a column a search emptied.
fn no_matches(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .w_full()
        .justify_center()
        .py(px(14.))
        .px(px(12.))
        .rounded(px(10.))
        .border_1()
        .border_color(t.veil(0x12))
        .child(div().text_size(px(12.)).text_color(t.text_faint).child("No matches"))
}

/// A blue text link ("Clear", "Show 6 earlier tasks").
fn link(id: &'static str, label: impl Into<SharedString>, t: &crate::theme::Tokens) -> Stateful<Div> {
    let hover = t.blue.opacity(0.8);
    div()
        .id(id)
        .flex_none()
        .text_size(px(12.))
        .text_color(t.blue)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |this| this.text_color(hover))
        .child(label.into())
}
