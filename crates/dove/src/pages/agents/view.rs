//! The board around the cards: its header with the search, the banner
//! when requests to the AI fail, the four columns, the composer at the
//! bottom and the open task's column.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, input::Input, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    AgentsPage, BOARD_HINT_MIN_WIDTH, BOARD_SINGLE_COL_BELOW, BOARD_TEAMMATE_WORDS_MIN_WIDTH, BOARD_WRAP_TABS_BELOW, OpenTask, Popup,
    ResizeTask, TASK_EDGE_LIT, TASK_GRIP,
    board::{self, Day},
    card::Card,
};
use crate::{
    kit::{Btn, Control as _, IconBtn, section_label},
    tasks::{self, Column},
    theme::tokens,
};

impl AgentsPage {
    /// "Tasks | Flows  in dove · 5 agents working" and the search; a
    /// narrow window ("Agents board at 1024") drops the project, narrows
    /// the search and starts tasks from "New task" instead of the composer.
    /// `total` tasks, `found` of them by the search; `new_task` shows "New
    /// task" while the composer is hidden ([`super::Dock`]).
    pub(super) fn render_header(
        &self,
        total: usize,
        found: usize,
        loading: bool,
        new_task: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let narrow = self.board_tabs(window);
        let board_width = self.board_width(window);
        let project = self.deps.project.read(cx);
        let tasks::Counts { working, paused, needs } = tasks::counts_of(Some(project.root()), cx);
        // Tasks held by Tasks at once sit in Working but nothing works on them.
        let waiting = tasks::waiting_of(Some(project.root()), cx);
        let project = project.name();
        // Agents you paused sit in Working too, not at work (#349).
        let paused_note = if paused > 0 { format!(" · {paused} paused") } else { String::new() };
        let state = if loading {
            "loading tasks".to_string()
        } else if total == 0 {
            "no tasks yet".to_string()
        } else if working > 0 && waiting > 0 {
            format!("{working} {} working{paused_note} · {waiting} waiting", if working == 1 { "agent" } else { "agents" })
        } else if working > 0 {
            format!("{working} {} working{paused_note}", if working == 1 { "agent" } else { "agents" })
        } else if paused > 0 {
            format!("{paused} paused")
        } else if needs > 0 {
            format!("{needs} {} you", if needs == 1 { "needs" } else { "need" })
        } else if waiting > 0 {
            format!("{waiting} waiting for a free slot")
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
        let search_width = if !narrow {
            240.
        } else if focused || searching {
            super::narrow_search_width(board_width)
        } else {
            112.
        };
        let search = div()
            .id("task-search")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(if narrow { 6. } else { 7. }))
            .w(px(search_width))
            .max_w_full()
            .h(px(if narrow { 25. } else { 28. }))
            .pl(px(if narrow { 9. } else { 10. }))
            .pr(px(if searching {
                8.
            } else if narrow {
                9.
            } else {
                10.
            }))
            .rounded(px(7.))
            .map(|this| {
                if focused {
                    this.bg(t.surface_active).border(px(1.5)).border_color(t.blue)
                } else {
                    this.bg(t.surface_subtle).border_1().border_color(t.border_subtle)
                }
            })
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
            .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(if narrow {
                12.
            } else {
                12.5
            }))))
            .when(!narrow || searching, |this| {
                this.child(
                    div().flex_none().text_size(px(11.5)).text_color(if searching { t.text_muted } else { t.text_faint }).child(count),
                )
            })
            .when(searching, |this| {
                this.child(
                    IconBtn::new("clear-search", IconName::X)
                        .name("Clear search")
                        .size(16., 16.)
                        .radius(4.)
                        .color(t.text_muted)
                        .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx))),
                )
            });
        if narrow {
            let controls = div()
                .flex()
                .flex_wrap()
                .flex_none()
                .max_w_full()
                .items_center()
                .gap_x(px(10.))
                .gap_y(px(8.))
                .child(search)
                .when(new_task, |this| this.child(self.new_task_button(cx)));
            return div()
                .flex()
                .flex_wrap()
                .flex_none()
                .w_full()
                .items_center()
                .justify_between()
                .gap_x(px(10.))
                .gap_y(px(8.))
                .pt(px(10.))
                .px(px(16.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w(px(180.))
                        .max_w_full()
                        .items_center()
                        .gap(px(10.))
                        .child(crate::pages::flows::tasks_flows_switch(false, &t))
                        // Here a press on it, which narrows the focused
                        // search, can't move it from under the pointer.
                        .child(self.teammate_button(false, cx))
                        .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(t.text_muted).truncate().child(state)),
                )
                .child(controls)
                .into_any_element();
        }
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
            .border_color(t.border_subtle)
            .child(crate::pages::flows::tasks_flows_switch(false, &t))
            .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text_muted).child(format!("in {project} · {state}")))
            .child(div().flex_1())
            .child(self.teammate_button(board_width >= BOARD_TEAMMATE_WORDS_MIN_WIDTH, cx))
            .child(search)
            .when(new_task, |this| this.child(self.new_task_button(cx)))
            .into_any_element()
    }

    /// "Work with a teammate": what Live Share does, with its Start and
    /// Join; "Team" while a session is on, which opens the Team block. Only
    /// its icon without `words`.
    fn teammate_button(&self, words: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let on = crate::live_share::is_on(cx);
        let label = if on { "Team" } else { "Work with a teammate" };
        let click = cx.listener(move |this, event: &ClickEvent, window, cx| {
            if on {
                crate::live_share::show_team(cx);
            } else {
                // Tab goes on to its Join and Start.
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                this.popup = Some(Popup::Teammate { anchor: event.position(), focus });
                cx.notify();
            }
        });
        let button = if words {
            Btn::new("teammate", label).ghost().tall().icon(IconName::Users).text_color(t.text_secondary).on_click(click).into_any_element()
        } else {
            IconBtn::new("teammate", IconName::Users).tooltip(label).on_click(click).into_any_element()
        };
        let place = div().relative().flex_none();
        // Before the button: it is laid out where the next child starts.
        #[cfg(test)]
        let place = place.child(super::card::track_bounds(&self.test_bounds, cx.entity_id(), "teammate"));
        place.child(button)
    }

    /// "New task": the board's composer, when nothing else shows it.
    fn new_task_button(&self, cx: &mut Context<Self>) -> Btn {
        Btn::new("new-task", "New task")
            .primary()
            .tall()
            .icon(IconName::Plus)
            .on_click(cx.listener(|this, _, window, cx| this.compose(window, cx)))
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
        let held: Vec<Entity<crate::agents::AgentSession>> = cards
            .iter()
            .filter(|card| matches!(card.stall, Some((board::Stall::Budget, _))))
            .map(|card| card.task.session.clone())
            .collect();
        // A model on this computer, from a held task's list, else the
        // first local one the model list has.
        let local: Option<std::sync::Arc<str>> = held
            .iter()
            .find_map(|session| {
                let models = session.read(cx).models().1;
                models.iter().find(|info| info.provider.as_deref().is_some_and(crate::ai::is_local_provider)).map(|info| info.id.clone())
            })
            .or_else(|| {
                tasks::model_choices(cx).into_iter().find(|choice| crate::ai::is_local_provider(&choice.provider)).map(|choice| choice.id)
            });
        let over_task =
            held.iter().find_map(|session| crate::spending::limit_of(session, cx).filter(|_| crate::spending::task_over(session, cx)));
        // A provider's own budget: named, and "Raise the budget" opens it.
        let provider: Option<std::sync::Arc<str>> =
            over_task.is_none().then(|| crate::ai::budget::providers_over(cx).into_iter().next()).flatten().map(Into::into);
        let (title, ends, set_in) =
            match (crate::spending::daily_limit(cx).filter(|_| crate::spending::daily_reached(cx)), over_task, &provider) {
                (Some(limit), ..) => {
                    (format!("You've reached today's {} limit", board::dollars(limit)), "the day ends", "Settings › Spending".to_string())
                }
                (None, Some(limit), _) => {
                    (format!("A task reached its {} limit", board::dollars(limit)), "you let it go on", "Settings › Spending".to_string())
                }
                (None, None, Some(provider)) => {
                    let name = crate::ai::ui::name_of(&crate::ai::ui::provider_names(), provider);
                    (
                        format!("You've reached {name}'s budget for this month"),
                        "the month ends",
                        format!("Settings › AI and models, in {name}'s ⋯ menu"),
                    )
                }
                (None, None, None) => (
                    "You've reached a provider's budget for this month".to_string(),
                    "the month ends",
                    "Settings › AI and models".to_string(),
                ),
            };
        // Today's limit: sheet 151912's banner, with the tasks it paused.
        if let Some(limit) = crate::spending::daily_limit(cx).filter(|_| crate::spending::daily_reached(cx)) {
            return Some(crate::flow_runs::trouble::today_banner(limit, &held, cx));
        }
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
                .border_color(t.border_subtle)
                // The design's lucide history has no asset; the clock, as
                // the usage limit's banner.
                .child(Icon::new(IconName::Clock).size(px(15.)).text_color(t.yellow))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(format!(
                            "You set it in {set_in}. Agents are paused until you raise it, switch to a local model, or {ends}."
                        ))),
                )
                .child(div().flex_1())
                .child(
                    Btn::new("raise-budget", if crate::spending::daily_reached(cx) { "Raise for today" } else { "Raise the budget" })
                        .primary()
                        .on_click(move |_, window, cx| {
                            if crate::spending::daily_reached(cx) {
                                crate::spending::raise_for_today(cx);
                            } else if let Some(provider) = provider.clone() {
                                crate::ai::dialog::open(crate::ai::dialog::Dialog::budget(provider), window, cx);
                            } else {
                                crate::spending::page::open(window, cx);
                            }
                        }),
                )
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
                            .control(gpui_kit::accesskit::Role::Button, "Pick a cheaper model", &t)
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|this| this.text_color(t.text))
                            .child("Pick a cheaper model")
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.pick_model(session.clone(), event.position(), window, cx)
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    /// "Can't reach Anthropic", "The answer from Venice broke off": agents
    /// retrying a request that failed pause, and go on by themselves once
    /// it goes through. A usage limit says which, when it lifts, and the
    /// ways to keep going. The budget's banner comes first.
    pub(super) fn render_banner(&self, cards: &[Card], cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(banner) = self.render_budget_banner(cards, cx) {
            return Some(banner);
        }
        // A key stopped working: the tasks it paused (flow_runs, frame 151255).
        if let Some(banner) = crate::flow_runs::paused::banner(cx) {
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
            // Paused by you: nothing failed, nothing to retry.
            if *stall == board::Stall::Paused {
                continue;
            }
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
                None => format!(
                    "{waiting} {} paused. Retrying in {retry}, or pick a way to continue.",
                    if waiting == 1 { "agent is" } else { "agents are" }
                ),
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
            // What the request ran into: "Can't reach Venice" only when no
            // connection opened, else "The answer from Venice broke off",
            // "Venice timed out after 300 s", "Rate limited by Venice".
            let kind = dove_llm::failure_kind(notice);
            let icon = if kind == dove_llm::FailureKind::Connect { IconName::Globe } else { IconName::TriangleAlert };
            (kind.headline(provider), line, icon, model.as_deref().and_then(board::status_page).map(|url| ("Status page", url)))
        };
        // Out of a limit: another model of the same provider, and a local
        // one, when the list has them.
        let (sibling, local_model) =
            if limited { board::limit_choices(&models, model.as_deref().unwrap_or_default()) } else { (None, None) };
        let (sibling, local_model) = (sibling.cloned(), local_model.cloned());
        let choices = sibling.is_some() || local_model.is_some();
        let switch_to = |label: String,
                         key: &'static str,
                         primary: bool,
                         to: std::sync::Arc<str>,
                         retrying: Vec<Entity<crate::agents::AgentSession>>| {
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
                .border_color(t.border_subtle)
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
                .when_some(local_model, |this, local| {
                    this.child(switch_to("Use a local model".into(), "use-local", false, local.id.clone(), retrying.clone()))
                })
                .when(!limited, |this| {
                    let retrying = retrying.clone();
                    this.child(Btn::new("retry-now", "Retry now").on_click(move |_, _, cx| {
                        for session in &retrying {
                            session.update(cx, |session, cx| session.retry_now(cx));
                        }
                    }))
                })
                .when(!limited || !choices, |this| {
                    this.child(Btn::new("switch-model", "Switch model").on_click(cx.listener(
                        move |this, event: &ClickEvent, window, cx| this.pick_model(session.clone(), event.position(), window, cx),
                    )))
                })
                .when_some(link, |this, (label, url)| {
                    this.child(
                        div()
                            .id("provider-page")
                            .control(gpui_kit::accesskit::Role::Link, label, &t)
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
        // A task dove's closing cut off waits for your Resume, open or not.
        let (cut, past) = self.split_past(past);
        let mut row = div().flex().flex_1().min_h_0().w_full().gap(px(12.)).pt(px(14.)).px(px(16.)).pb(px(16.));
        for (ix, column) in Column::ALL.into_iter().enumerate() {
            let shown: Vec<&Card> = columns[ix].iter().map(|ix| &cards[*ix]).collect();
            // Tasks waiting for a free slot: a group of their own under
            // those at work, which the count leaves out (#350).
            let (shown, slot) = super::waiting_group(column, shown);
            let done = column == Column::Done;
            let waiting: &[(usize, Day)] = if column == Column::NeedsYou { &cut } else { &[] };
            let count = shown.len() + waiting.len() + if done { past.len() } else { 0 };
            let body = if done {
                self.render_done_column(&shown, &past, earlier, searching, cx)
            } else {
                let mut body = div().flex().flex_col().gap(px(8.));
                if shown.is_empty() && slot.is_empty() && waiting.is_empty() && searching {
                    body = body.child(no_matches(cx));
                }
                for card in shown.iter() {
                    body = body.child(self.render_card(card, cx));
                }
                for (ix, day) in waiting {
                    body = body.child(self.render_past(&self.past[*ix], *day, false, cx));
                }
                if !slot.is_empty() {
                    body = body.child(waiting_head(slot.len(), cx));
                }
                for card in slot.iter() {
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
            // It turns while an agent in the column works.
            Column::Working if count > 0 => crate::kit::spinner(13., t.text_secondary).into_any_element(),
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

    /// A narrow window's board ("Agents board at 1024"): the four columns
    /// as a switch over a two-wide grid of the picked one's cards.
    pub(super) fn render_narrow_board(
        &self,
        cards: &[Card],
        columns: &[Vec<usize>; 4],
        past: &[(usize, Day)],
        earlier: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let board_width = self.board_width(window);
        let single_column = board_width < BOARD_SINGLE_COL_BELOW;
        let show_hint = board_width >= BOARD_HINT_MIN_WIDTH;
        let hint = if crate::narrow::Fit::of(window).board_tabs {
            "Wider windows show all four side by side"
        } else {
            "Narrow the task column to show all four"
        };
        let searching = !self.query.trim().is_empty();
        // A task dove's closing cut off waits for your Resume, open or not.
        let (cut, past) = self.split_past(past);
        let picked = self.narrow_column(columns, !cut.is_empty());
        let picked_ix = Column::ALL.iter().position(|column| *column == picked).unwrap_or(0);
        let switch = div()
            .id("board-columns")
            .flex()
            .when(board_width < BOARD_WRAP_TABS_BELOW, |this| this.flex_wrap())
            .flex_none()
            .max_w_full()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.surface_subtle)
            .role(gpui_kit::accesskit::Role::TabList)
            .aria_label("Columns")
            .children(Column::ALL.into_iter().enumerate().map(|(ix, column)| {
                let on = column == picked;
                // Working counts the tasks at work, not those waiting for a
                // free slot (#350).
                let count = columns[ix].iter().filter(|ix| column != Column::Working || !cards[**ix].task.queued).count()
                    + match column {
                        Column::Done => past.len(),
                        Column::NeedsYou => cut.len(),
                        _ => 0,
                    };
                let mark = match column {
                    Column::NeedsYou => div().size(px(8.)).rounded_full().bg(t.yellow).into_any_element(),
                    Column::Working if count > 0 => crate::kit::spinner(13., if on { t.text } else { t.text_secondary }).into_any_element(),
                    Column::Working => Icon::new(IconName::LoaderCircle)
                        .size(px(13.))
                        .text_color(if on { t.text } else { t.text_secondary })
                        .into_any_element(),
                    Column::ReadyToReview => Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green).into_any_element(),
                    Column::Done => {
                        Icon::new(IconName::Check).size(px(14.)).text_color(if on { t.text } else { t.text_secondary }).into_any_element()
                    }
                };
                let label = if column == Column::Done { "Done today" } else { column.label() };
                let hover = t.surface_hover;
                div()
                    .id(("board-column", ix))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .pt(px(5.))
                    .pb(px(5.))
                    .pl(px(10.))
                    .pr(px(11.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(on, |this| this.bg(t.surface_active))
                    .when(!on, |this| this.hover(move |this| this.bg(hover)))
                    .control(gpui_kit::accesskit::Role::Tab, format!("{label}, {count}"), &t)
                    .aria_selected(on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.narrow_column = Some(column);
                        cx.notify();
                    }))
                    .child(mark)
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(if on { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                            .text_color(if on { t.text } else { t.text_secondary })
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(if column == Column::NeedsYou && count > 0 { t.yellow } else { t.text_muted })
                            .child(count.to_string()),
                    )
            }));
        let shown: Vec<&Card> = columns[picked_ix].iter().map(|ix| &cards[*ix]).collect();
        let (shown, slot) = super::waiting_group(picked, shown);
        let waiting: &[(usize, Day)] = if picked == Column::NeedsYou { &cut } else { &[] };
        let body = if picked == Column::Done {
            self.render_done_column(&shown, &past, earlier, searching, cx).into_any_element()
        } else if shown.is_empty() && slot.is_empty() && waiting.is_empty() && searching {
            no_matches(cx).into_any_element()
        } else {
            let mut tiles: Vec<AnyElement> = shown.iter().map(|card| self.render_card(card, cx)).collect();
            tiles.extend(waiting.iter().map(|(ix, day)| self.render_past(&self.past[*ix], *day, false, cx)));
            let add_tiles = |mut grid: Div, items: Vec<AnyElement>| {
                if single_column {
                    for item in items {
                        grid = grid.child(item);
                    }
                    grid
                } else {
                    pairs(grid, items)
                }
            };
            let mut grid = add_tiles(div().flex().flex_col().gap(px(10.)), tiles);
            // Waiting for a free slot: a group of their own (#350).
            if !slot.is_empty() {
                grid = grid.child(waiting_head(slot.len(), cx));
                grid = add_tiles(grid, slot.iter().map(|card| self.render_card(card, cx)).collect());
            }
            grid.into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(12.))
            .pt(px(12.))
            .px(px(16.))
            .pb(px(16.))
            .child(div().flex().flex_none().items_center().gap(px(8.)).child(switch).when(show_hint, |this| {
                this.child(div().flex_1()).child(div().text_size(px(11.5)).text_color(t.text_faint).whitespace_nowrap().child(hint))
            }))
            .child(div().id("board-narrow-cards").flex_1().min_h_0().overflow_y_scroll().child(body))
            .into_any_element()
    }

    /// Done today, then (with the history open) the days before, and the
    /// way to them.
    fn render_done_column(&self, shown: &[&Card], past: &[(usize, Day)], earlier: usize, searching: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        // Live and past tasks together: by day, the latest first.
        let mut items: Vec<(i64, Day, Option<&Card>, Option<usize>)> = shown
            .iter()
            .map(|card| {
                (card.finished.duration_since(std::time::UNIX_EPOCH).map_or(0, |at| at.as_millis() as i64), card.day, Some(*card), None)
            })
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
            body = body.child(div().flex().w_full().py(px(6.)).px(px(10.)).child(
                link("show-earlier", format!("Show {earlier} earlier {}", if earlier == 1 { "task" } else { "tasks" }), &t).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.show_earlier = true;
                        this.enrich_past(cx);
                        cx.notify();
                    }),
                ),
            ));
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
                .child(
                    IconBtn::new("drop-carry", IconName::X)
                        .size(20., 12.)
                        .tooltip("Start on its own")
                        .on_click(cx.listener(|this, _, _, cx| this.drop_carry(cx))),
                )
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
    pub(super) fn render_task_column(&self, open: &OpenTask, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let title = tasks::title(open.session.read(cx));
        let session = open.session.clone();
        let session_graph = open.session.clone();
        let width = self.effective_task_width(window);
        let lit = self.task_edge_hovered || self.resizing_task;
        let dragging = self.resizing_task;
        let on_blue = if t.dark { t.mark_bg } else { t.on_primary };
        let page = cx.weak_entity();
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(width))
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
                    .border_color(t.border_subtle)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(title),
                    )
                    .child(
                        Btn::new("open-task-graph", "Graph")
                            .icon(IconName::Workflow)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_graph(session_graph.clone(), window, cx))),
                    )
                    .child(
                        Btn::new("open-in-code", "Open in Code")
                            .icon(IconName::FileText)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_in_code(session.clone(), window, cx))),
                    )
                    .child(
                        IconBtn::new("close-task", IconName::X)
                            .size(26., 16.)
                            .tooltip("Close")
                            .on_click(cx.listener(|this, _, window, cx| this.close_task(window, cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(open.view.clone()))
            .when(lit, |this| this.child(div().absolute().top_0().bottom_0().left(px(-2.)).w(px(TASK_EDGE_LIT)).bg(t.blue)))
            .when_some(self.task_drag_y.filter(|_| dragging), |this, y| {
                this.child(
                    div()
                        .absolute()
                        .left(px(14.))
                        .top((y - px(10.)).max(px(8.)))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .bg(t.blue)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(on_blue)
                        .whitespace_nowrap()
                        .child(format!("Task · {} px", width.round() as i32)),
                )
            })
            .child(
                div()
                    .id("agents-task-resize-edge")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-4.))
                    .w(px(TASK_GRIP))
                    .cursor_col_resize()
                    .occlude()
                    .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                        if this.task_edge_hovered != *inside {
                            this.task_edge_hovered = *inside;
                            cx.notify();
                        }
                    }))
                    .when(!dragging, |this| {
                        this.tooltip(|window, cx| Tooltip::new("Drag to resize · double-click to reset").build(window, cx))
                    })
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            cx.stop_propagation();
                            this.reset_task_width(cx);
                        }
                    }))
                    .on_drag(ResizeTask, move |drag, _, _, cx| {
                        cx.stop_propagation();
                        let _ = page.update(cx, |this, cx| {
                            this.resizing_task = true;
                            cx.notify();
                        });
                        cx.new(|_| drag.clone())
                    }),
            )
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
        .border_color(t.border_subtle)
        .child(div().text_size(px(12.)).text_color(t.text_faint).child("No matches"))
}

/// The Working column's head for the tasks waiting for a free slot
/// (Settings › Agents › Tasks at once): "Waiting for a free slot  1".
fn waiting_head(count: usize, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .pt(px(6.))
        .px(px(4.))
        .child(Icon::new(IconName::Clock).size(px(12.)).text_color(t.text_muted))
        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Waiting for a free slot"))
        .child(div().text_size(px(12.)).text_color(t.text_muted).child(count.to_string()))
}

/// `tiles` added to `grid` two to a row; an odd last one keeps its half.
fn pairs(mut grid: Div, tiles: Vec<AnyElement>) -> Div {
    let mut tiles = tiles.into_iter();
    while let Some(first) = tiles.next() {
        let second = tiles.next();
        grid = grid.child(
            div()
                .flex()
                .w_full()
                .gap(px(10.))
                .child(div().flex_1().min_w_0().child(first))
                .child(div().flex_1().min_w_0().children(second)),
        );
    }
    grid
}

/// A blue text link ("Clear", "Show 6 earlier tasks").
fn link(id: &'static str, label: impl Into<SharedString>, t: &crate::theme::Tokens) -> Stateful<Div> {
    let label: SharedString = label.into();
    let hover = t.blue.opacity(0.8);
    div()
        .id(id)
        .flex_none()
        .text_size(px(12.))
        .text_color(t.blue)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |this| this.text_color(hover))
        .control(gpui_kit::accesskit::Role::Link, label.clone(), t)
        .child(label)
}
