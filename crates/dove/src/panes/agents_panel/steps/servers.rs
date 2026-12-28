//! Servers it starts (`service start web`, Service cards): a card of its
//! own (cell "A server it left running") that says, while the service is
//! alive, what runs and how to reach it: "Service  docs" with "ready :4321
//! · 2s", its command, "Running since 14:02 · stops when the chat ends",
//! and Open (its page), Logs (its terminal tab) and Stop. Once it ended,
//! or a later card of the same service took over, it folds to its header
//! ("Service  watcher  exited 1  ›"), which opens it again.

use std::time::{Duration, UNIX_EPOCH};

use dove_agent::tools::service::{FeedStatus, ServiceFeed};
use dove_agents::{Item, ServiceCard, ServiceState, ToolCall, ToolCard};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;

use super::{
    Body, Kind, Tone, card,
    log::pill,
    testing::{foot, quiet_link, with_workspace},
};
use crate::{
    kit::Control as _,
    panes::agents_panel::{
        chat::{From, Row},
        task_view::TaskView,
    },
    theme::Tokens,
};

pub(super) struct Servers;

impl Kind for Servers {
    fn id(&self) -> &'static str {
        "servers"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Service(_))) || call.title.starts_with("service ")
    }

    fn is_card(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Service(_)))
    }

    fn card(&self, call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let Some(ToolCard::Service(service)) = &call.card else { return None };
        let t = body.t;
        let feed = crate::tool_watch::service_tabs(cx).read(cx).find(service.pid);
        let live = feed.as_ref().map(ServiceFeed::status);
        let waits = feed.as_ref().and_then(ServiceFeed::waits);
        let (label, tone) = state_pill(service, live, waits);
        // The latest word on a service that runs shows whole; the rest fold.
        let latest = body.view.source(body.at.from, cx).is_some_and(|source| latest(source.read(cx).items(), call, service));
        let running = matches!(live, Some(FeedStatus::Running { .. }));
        let opened = body.view.open_steps.contains(&(body.at.from, body.at.item));
        let whole = (latest && running) != opened;
        let folds = !(latest && running);
        let chevron = folds.then(|| {
            let icon = if whole { IconName::ChevronDown } else { IconName::ChevronRight };
            Icon::new(icon).size(px(12.)).text_color(t.text_faint)
        });
        let end = h_flex().gap(px(7.)).child(pill(label.into(), tone, t)).children(chevron).into_any_element();
        let head = card::header(IconName::Server, "Service", Some(service.name.clone().into()), Some(end), t);
        let head = if folds {
            let (from, item) = (body.at.from, body.at.item);
            let hover = t.surface_hover;
            head.id(body.at.id("service-head"))
                .control(accesskit::Role::Button, format!("Service {}", service.name), t)
                .aria_expanded(whole)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_card(from, item, cx)))
                .into_any_element()
        } else {
            head.into_any_element()
        };
        let mut shell = card::shell(t).child(head);
        if !whole {
            return Some(shell.into_any_element());
        }
        shell = shell.child(
            card::body()
                .child(command_line(&service.command, t))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(note(service, live))),
        );
        let mut left = Vec::new();
        let mut right = Vec::new();
        // Its page once the port answers: a starting service has none yet.
        if let (Some(port), true, false) = (service.port, running, service.state == ServiceState::Starting) {
            left.push(
                card::link(body.at.id("service-open"), "Open", t)
                    .on_click(move |_, _, cx| crate::automation::open_url(&format!("http://localhost:{port}"), cx))
                    .into_any_element(),
            );
        }
        if let Some(feed) = feed.clone() {
            left.push(
                quiet_link(body.at.id("service-logs"), "Logs", t)
                    .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                        let feed = feed.clone();
                        with_workspace(window, cx, move |workspace, window, cx| workspace.show_service(feed, window, cx));
                    }))
                    .into_any_element(),
            );
        }
        if let (Some(feed), true) = (feed, running) {
            let (from, item) = (body.at.from, body.at.item);
            right.push(
                quiet_link(body.at.id("service-stop"), "Stop", t)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let feed = feed.clone();
                        let stopping = cx.background_executor().spawn(async move { feed.stop() });
                        cx.spawn(async move |view, cx| {
                            stopping.await;
                            let _ = view.update(cx, |view, cx| view.service_card_changed(from, item, cx));
                        })
                        .detach();
                    }))
                    .into_any_element(),
            );
        }
        if !left.is_empty() || !right.is_empty() {
            shell = shell.child(foot(left, right, t));
        }
        Some(shell.into_any_element())
    }
}

impl TaskView {
    /// Service card `item` of `from`'s transcript changed height (its
    /// service stopped).
    fn service_card_changed(&mut self, from: From, item: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.iter().position(|row| *row == Row::Card { from, item }) {
            self.remeasure_chat_row(row);
        }
        cx.notify();
    }
}

/// `$ npm run dev` in a dark box.
fn command_line(command: &str, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(6.))
        .py(px(4.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(t.shade(0x47))
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .child(div().flex_none().text_color(t.text_faint).child("$"))
        .child(
            div().min_w_0().truncate().text_color(t.text).child(SharedString::from(command.lines().next().unwrap_or_default().to_string())),
        )
}

/// Whether no later call of `items` has a card of the same service.
fn latest(items: &[Item], call: &ToolCall, service: &ServiceCard) -> bool {
    let Some(at) = items.iter().position(|item| matches!(item, Item::Tool(other) if other.id == call.id)) else { return true };
    !items[at + 1..]
        .iter()
        .any(|item| matches!(item, Item::Tool(other) if matches!(&other.card, Some(ToolCard::Service(card)) if card.name == service.name)))
}

/// Where it is now, by what its process says first (it may have ended
/// since the card), then by the card: "ready :4321 · 2s", "exited 1".
fn state_pill(service: &ServiceCard, live: Option<FeedStatus>, waits: Option<ServiceState>) -> (String, Tone) {
    match live {
        Some(FeedStatus::Stopped { .. }) => return ("stopped".into(), Tone::Quiet),
        Some(FeedStatus::Exited { code: Some(code), .. }) if code != 0 => return (format!("exited {code}"), Tone::Bad),
        Some(FeedStatus::Exited { .. }) => return ("exited".into(), Tone::Quiet),
        Some(FeedStatus::Running { .. }) | None => {}
    }
    // What it waits for now, else what the card said.
    let state = match (live, waits, &service.state) {
        (Some(_), Some(waits), shown) if *shown != ServiceState::Starting => waits,
        (Some(_), None, ServiceState::Waiting { .. } | ServiceState::Stalled) => ServiceState::Running,
        (_, _, shown) => shown.clone(),
    };
    match (live, state) {
        (_, ServiceState::Exited { code: Some(code) }) if code != 0 => (format!("exited {code}"), Tone::Bad),
        (_, ServiceState::Exited { .. }) => ("exited".into(), Tone::Quiet),
        (_, ServiceState::Stopped) => ("stopped".into(), Tone::Quiet),
        // Gone with its chat.
        (None, _) => ("ended".into(), Tone::Quiet),
        (_, ServiceState::Starting) => ("starting".into(), Tone::Quiet),
        (_, ServiceState::Ready) => {
            let mut label = "ready".to_string();
            if let Some(port) = service.port {
                label.push_str(&format!(" :{port}"));
            }
            // Whole seconds ("2s"): the probe that saw it ready polls.
            if let Some(ready) = service.ready_in {
                let ready = if ready >= 1.0 { ready.round() } else { ready };
                label.push_str(&format!(" \u{b7} {}", crate::display_fmt::format_precise_elapsed(Duration::from_secs_f64(ready))));
            }
            (label, Tone::Good)
        }
        (_, ServiceState::Running) => ("running".into(), Tone::Good),
        (_, ServiceState::NotReady) => ("not ready".into(), Tone::Needs),
        (_, ServiceState::Waiting { on }) => (format!("waiting for {on}"), Tone::Needs),
        (_, ServiceState::Stalled) => ("stalled".into(), Tone::Needs),
        (_, ServiceState::ServesError { status }) => (format!("serves {status}"), Tone::Bad),
    }
}

/// "Running since 14:02 · stops when the chat ends", or how it ended.
fn note(service: &ServiceCard, live: Option<FeedStatus>) -> String {
    let started = UNIX_EPOCH + Duration::from_millis(service.started_at.max(0) as u64);
    let since = chrono::DateTime::<chrono::Local>::from(started).format("%H:%M");
    match live {
        Some(FeedStatus::Running { .. }) => format!("Running since {since} \u{b7} stops when the chat ends"),
        Some(FeedStatus::Stopped { after }) => format!("Stopped after {}", super::clock(after)),
        Some(FeedStatus::Exited { code: Some(code), after }) => format!("Exited with code {code} after {}", super::clock(after)),
        Some(FeedStatus::Exited { code: None, after }) => format!("Exited after {}", super::clock(after)),
        None => match (&service.state, service.ran_for) {
            (ServiceState::Stopped, Some(ran)) => format!("Stopped after {}", super::clock(Duration::from_secs_f64(ran))),
            (ServiceState::Exited { code: Some(code) }, _) => format!("Exited with code {code}"),
            (ServiceState::Exited { code: None }, _) => "Exited".to_string(),
            _ => format!("Started {since} \u{b7} ended with its chat"),
        },
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn card(state: ServiceState) -> ServiceCard {
        ServiceCard {
            name: "docs".into(),
            command: "npm run dev".into(),
            cwd: "C:/code/docs".into(),
            pid: 42,
            state,
            port: Some(4321),
            ready_in: Some(2.0),
            log: Vec::new(),
            started_at: 0,
            ran_for: None,
        }
    }

    const UP: Option<FeedStatus> = Some(FeedStatus::Running { up: Duration::from_secs(5) });

    #[test]
    fn a_ready_service_says_its_port_and_how_long_it_took() {
        assert_eq!(state_pill(&card(ServiceState::Ready), UP, None), ("ready :4321 \u{b7} 2s".to_string(), Tone::Good));
        let slower = ServiceCard { ready_in: Some(3.012), ..card(ServiceState::Ready) };
        assert_eq!(state_pill(&slower, UP, None).0, "ready :4321 \u{b7} 3s");
    }

    #[test]
    fn what_its_process_says_now_comes_before_the_card() {
        let exited = Some(FeedStatus::Exited { code: Some(1), after: Duration::from_secs(3) });
        assert_eq!(state_pill(&card(ServiceState::Ready), exited, None), ("exited 1".to_string(), Tone::Bad));
        let stopped = Some(FeedStatus::Stopped { after: Duration::from_secs(3) });
        assert_eq!(state_pill(&card(ServiceState::Ready), stopped, None).0, "stopped");
        // Its chat ended and took it along.
        assert_eq!(state_pill(&card(ServiceState::Ready), None, None).0, "ended");
    }

    #[test]
    fn a_service_waiting_for_someone_says_so_until_answered() {
        let on = ServiceState::Waiting { on: "input".into() };
        assert_eq!(state_pill(&card(ServiceState::Running), UP, Some(on.clone())), ("waiting for input".to_string(), Tone::Needs));
        assert_eq!(state_pill(&card(on), UP, None), ("running".to_string(), Tone::Good));
    }

    #[test]
    fn only_the_latest_card_of_a_service_is_its_word() {
        let call = |id: &str, name: &str| ToolCall {
            id: id.into(),
            kind: dove_agents::ToolKind::Execute,
            title: format!("service start {name}"),
            status: dove_agents::ToolStatus::Done,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: Some(ToolCard::Service(ServiceCard { name: name.into(), ..card(ServiceState::Ready) })),
            input: None,
            exit: None,
        };
        let items = vec![Item::Tool(call("a", "docs")), Item::Tool(call("b", "watcher")), Item::Tool(call("c", "docs"))];
        let Item::Tool(first) = &items[0] else { unreachable!() };
        let Some(ToolCard::Service(docs)) = &first.card else { unreachable!() };
        assert!(!latest(&items, first, docs));
        let Item::Tool(watcher) = &items[1] else { unreachable!() };
        let Some(ToolCard::Service(watching)) = &watcher.card else { unreachable!() };
        assert!(latest(&items, watcher, watching));
    }
}
