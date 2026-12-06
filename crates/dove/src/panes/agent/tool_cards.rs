//! The tool cards: what the debug, service, build, lsp, web and edit tools
//! found or did, drawn as `design/agent-tools/tool-cards.png` draws them. A
//! card has a header (icon, title, a mono subtitle, a status pill), a body
//! per tool and a footer with one click to the panel that shows it live: the
//! Debug panel, the service's terminal tab (Open, Logs, Stop), the test
//! explorer (Rerun failed) and Problems, the Changes view, the browser. An
//! edit card only shows what the call changed; nothing on it runs anything.
//!
//! A card updates in place while its call runs (a service starting, a
//! build running). An older card (a later one of its lineage came, or its
//! turn isn't the latest) folds to its header row; a click opens it.

use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dove_agent::tools::service::FeedStatus;
use dove_agents::{
    BuildCard, BuildJob, BuildState, CardDiagnostic, DebugCard, DebugState, EditCard, EditCardFile, Item, LspCard, Place,
    ServiceCard, ServiceState, Severity, ToolCard, ToolStatus, WebCard,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _, h_flex, spinner::Spinner, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentPanel, Block, clip, flock, format_duration, format_span};
use crate::{chrome::agent_stack::format_cost, theme::Tokens, tool_watch};

/// Rows of source, log and lists a card shows.
const LOG_LINES: usize = 6;
const LIST_ROWS: usize = 6;
/// Sources a search card names.
const SOURCES: usize = 4;
/// The widest a header's subtitle runs before it is cut.
const SUBTITLE_CHARS: usize = 64;
/// Changed lines an edit card shows, over all its files. Most edits are a
/// few lines and show whole; 24 rows (about 450 px) stop a long one from
/// pushing the chat around it off the screen.
const EDIT_LINES: usize = 24;
/// An edit row, as tall as an edit step's preview rows in the work log.
const EDIT_ROW_HEIGHT: f32 = 19.;
/// The widest a changed line runs before it is cut: past the card's width
/// anyway, and a minified line would otherwise be laid out whole.
const EDIT_LINE_CHARS: usize = 240;

/// What a card's header says.
struct Head {
    icon: IconName,
    title: SharedString,
    subtitle: SharedString,
    pill: Option<Pill>,
    /// The call still runs: a spinner beside the pill.
    running: bool,
}

/// A status pill: tinted by `tone`, or neutral.
struct Pill {
    label: SharedString,
    tone: Option<Hsla>,
}

impl Pill {
    fn tone(label: impl Into<SharedString>, tone: Hsla) -> Option<Self> {
        Some(Self { label: label.into(), tone: Some(tone) })
    }

    fn neutral(label: impl Into<SharedString>) -> Option<Self> {
        Some(Self { label: label.into(), tone: None })
    }
}

/// A footer: its note, and its actions.
struct Foot {
    note: SharedString,
    actions: Vec<AnyElement>,
}

impl AgentPanel {
    /// The card of tool item `ix`; open unless the user folded it, or it is
    /// old (`current` false) and the user didn't open it.
    pub(super) fn render_card(&self, ix: usize, current: bool, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let Some(Item::Tool(call)) = session.read(cx).items().get(ix) else {
            return div().into_any_element();
        };
        let Some(card) = call.card.clone() else {
            return div().into_any_element();
        };
        let running = matches!(call.status, ToolStatus::Pending | ToolStatus::Running);
        let open = self.card_open.get(&ix).copied().unwrap_or(current || running);
        let live_service = match &card {
            ToolCard::Service(service) => tool_watch::service_status(service.pid, cx).map(Some),
            _ => None,
        };
        // A card is drawn once, and its service goes on.
        let card = match card {
            ToolCard::Service(mut service) => {
                let waits = tool_watch::service_waits(service.pid, cx);
                service.state = service_state_now(service.state, live_service.flatten(), waits);
                ToolCard::Service(service)
            }
            other => other,
        };
        let head = match &card {
            ToolCard::Debug(card) => debug_head(card, t),
            ToolCard::Service(card) => service_head(card, live_service.flatten(), t),
            ToolCard::Build(card) => build_head(card, t),
            ToolCard::Lsp(card) => lsp_head(card, t),
            ToolCard::Web(card) => web_head(card, t),
            ToolCard::Edit(card) => edit_head(card, |path| self.shown_path(Path::new(path))),
        };
        let head = Head { running, ..head };
        let header = self.card_header(ix, open, head, t, cx);
        if !open {
            return frame(t).child(header).into_any_element();
        }
        let (body, foot) = match &card {
            ToolCard::Debug(card) => self.debug_body(ix, card, t, cx),
            ToolCard::Service(card) => self.service_body(ix, card, live_service.flatten(), t, cx),
            ToolCard::Build(card) => self.build_body(ix, card, t, cx),
            ToolCard::Lsp(card) => self.lsp_body(ix, card, t, cx),
            ToolCard::Web(card) => self.web_body(ix, card, t),
            ToolCard::Edit(card) => self.edit_body(card, t),
        };
        frame(t)
            .child(header.border_b_1().border_color(t.border))
            .children(body.map(|body| v_flex().w_full().px(px(16.)).py(px(12.)).gap(px(10.)).child(body)))
            .child(footer(foot, t))
            .into_any_element()
    }

    /// Fold or open card `ix`.
    fn toggle_card(&mut self, ix: usize, open: bool, cx: &mut Context<Self>) {
        self.card_open.insert(ix, !open);
        self.remeasure_where(|block| matches!(block, Block::Card { item, .. } if *item == ix), cx);
        cx.notify();
    }

    fn card_header(&self, ix: usize, open: bool, head: Head, t: &Tokens, cx: &Context<Self>) -> Stateful<Div> {
        let pill = head.pill.map(|pill| match pill.tone {
            Some(tone) => tinted_pill(pill.label, tone),
            None => neutral_pill(pill.label, t),
        });
        h_flex()
            .id(ElementId::NamedInteger("tool-card-head".into(), ix as u64))
            .w_full()
            .min_w_0()
            .h(px(38.))
            .px(px(14.))
            .gap(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_card(ix, open, cx)))
            .child(Icon::new(head.icon).size(px(14.)).text_color(t.text_secondary))
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(head.title))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(head.subtitle),
            )
            .child(div().flex_1())
            .when(head.running, |this| this.child(Spinner::new().xsmall().color(t.accent)))
            .children(pill)
            .when(!open, |this| this.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)))
    }

    /// `path` relative to the agent's folder, with forward slashes.
    fn shown_path(&self, path: &Path) -> String {
        let relative = path.strip_prefix(&self.cwd).unwrap_or(path);
        relative.to_string_lossy().replace('\\', "/")
    }

    /// `src/lib.rs:7:18`.
    fn shown_place(&self, place: &Place) -> String {
        let mut shown = self.shown_path(&place.path);
        if place.line > 0 {
            shown.push_str(&format!(":{}", place.line));
            if place.col > 0 {
                shown.push_str(&format!(":{}", place.col));
            }
        }
        shown
    }

    /// Open `place` in an editor block at its line.
    fn open_place(&self, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.absolute(&place.path);
        let (line, col) = (place.line, place.col);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, col, window, cx));
        });
    }

    // ------------------------------------------------------------ debug

    fn debug_body(&self, ix: usize, card: &DebugCard, t: &Tokens, cx: &Context<Self>) -> (Option<AnyElement>, Foot) {
        let mut body = v_flex().w_full().gap(px(10.));
        let mut at = Vec::new();
        if let Some(location) = &card.location {
            at.push(format!("at {}", short_place(location)));
        }
        if let Some(after) = card.after.filter(|_| card.state == DebugState::Paused) {
            at.push(format!("stopped after {}", format_duration(Duration::from_secs_f64(after))));
        }
        let reason_color = if card.exception { t.danger } else { t.text };
        body = body.child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(14.))
                .child(div().flex_none().max_w(px(420.)).text_size(px(13.)).text_color(reason_color).child(clip(&card.reason, 90)))
                .when(!at.is_empty(), |this| {
                    this.child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_size(px(12.)).text_color(t.text_muted).child(at.join(" · ")))
                }),
        );
        if !card.source.is_empty() {
            let rows = card.source.iter().map(|line| {
                let comment = ["//", "#", "--", "/*", "*"].iter().any(|mark| line.text.trim_start().starts_with(mark));
                h_flex()
                    .w_full()
                    .h(px(20.))
                    .px(px(10.))
                    .gap(px(14.))
                    .when(line.current, |this| this.bg(t.warning.opacity(0.13)))
                    .child(div().flex_none().w(px(24.)).text_right().text_color(t.line_number).child(line.number.to_string()))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(if comment { t.text_muted } else { t.text })
                            .child(line.text.clone()),
                    )
            });
            body = body.child(
                v_flex().w_full().py(px(4.)).rounded(px(6.)).bg(t.well_bg).font_family(t.mono_font.clone()).text_size(px(12.)).children(rows),
            );
        }
        if !card.stack.is_empty() || !card.locals.is_empty() {
            let label = |text: &'static str| div().text_size(px(12.)).text_color(t.text_muted).child(text);
            let frames = card.stack.iter().take(LIST_ROWS).enumerate().map(|(n, frame)| {
                let place = frame.location.clone();
                let shown = frame.location.as_ref().map_or_else(|| frame.place.clone(), short_place);
                h_flex()
                    .id(ElementId::NamedInteger("tool-card-frame".into(), ((ix as u64) << 8) | n as u64))
                    .w_full()
                    .min_w_0()
                    .gap(px(10.))
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .when_some(place, |this, place| {
                        this.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_place(&place, window, cx)))
                    })
                    .child(div().flex_none().text_color(t.text_muted).child(format!("#{n}")))
                    .child(div().flex_none().w(px(170.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(t.text).child(frame.name.clone()))
                    .child(div().flex_none().text_color(t.text_secondary).child(shown))
            });
            let locals = card.locals.iter().map(|local| {
                let color = if local.null { t.danger } else { t.text };
                div()
                    .flex_none()
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(if local.null { t.danger.opacity(0.12) } else { t.pill_bg })
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(color)
                    .child(format!("{} = {}", local.name, clip(&local.value, 32)))
            });
            body = body.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(24.))
                    .child(v_flex().flex_1().min_w_0().gap(px(4.)).child(label("Stack")).children(frames))
                    .when(!card.locals.is_empty(), |this| {
                        this.child(v_flex().flex_1().min_w_0().gap(px(6.)).child(label("Locals")).child(h_flex().flex_wrap().gap(px(8.)).children(locals)))
                    }),
            );
        }
        let mut note = Vec::new();
        if card.breakpoint_hits > 0 {
            note.push(if card.breakpoint_hits == 1 { "Breakpoint 1 hit".to_owned() } else { format!("Breakpoints {} hits", card.breakpoint_hits) });
        }
        if card.steps > 0 {
            note.push(plural(card.steps, "step", "steps"));
        }
        if card.evaluations > 0 {
            note.push(plural(card.evaluations, "evaluation", "evaluations"));
        }
        if note.is_empty() {
            note.push(match card.state {
                DebugState::Starting => "Starting the session".to_owned(),
                DebugState::Running => "The program runs".to_owned(),
                DebugState::Paused => "Paused".to_owned(),
                DebugState::Ended => "The session ended".to_owned(),
            });
        }
        let open = action(ElementId::NamedInteger("tool-card-debug".into(), ix as u64), "Open in Debug panel →", t)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let workspace = this.deps.workspace.clone();
                window.defer(cx, move |window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| crate::panes::debug::show_panes(workspace, window, cx));
                });
            }))
            .into_any_element();
        (Some(body.into_any_element()), Foot { note: note.join(" · ").into(), actions: vec![open] })
    }

    // ------------------------------------------------------------ service

    fn service_body(
        &self,
        ix: usize,
        card: &ServiceCard,
        live: Option<FeedStatus>,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> (Option<AnyElement>, Foot) {
        let body = (!card.log.is_empty()).then(|| {
            let lines = card.log.iter().rev().take(LOG_LINES).rev().map(|line| {
                div().w_full().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(line.clone())
            });
            v_flex()
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .gap(px(3.))
                .rounded(px(6.))
                .bg(t.well_bg)
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .text_color(t.text)
                .children(lines)
                .into_any_element()
        });
        let started = UNIX_EPOCH + Duration::from_millis(card.started_at.max(0) as u64);
        let note = match live {
            Some(FeedStatus::Running { .. }) => format!("Running since {} · stops when the chat ends", clock(started)),
            Some(FeedStatus::Stopped { after }) => format!("Stopped after {}", format_span(after)),
            Some(FeedStatus::Exited { code, after }) => match code {
                Some(code) => format!("Exited with code {code} after {}", format_span(after)),
                None => format!("Exited after {}", format_span(after)),
            },
            None => match (&card.state, card.ran_for) {
                (ServiceState::Stopped, Some(ran)) => format!("Stopped after {}", format_span(Duration::from_secs_f64(ran))),
                (ServiceState::Exited { code: Some(code) }, _) => format!("Exited with code {code}"),
                (ServiceState::Exited { code: None }, _) => "Exited".to_owned(),
                _ => format!("Started {} · ended with its chat", clock(started)),
            },
        };
        let running = matches!(live, Some(FeedStatus::Running { .. }));
        let mut actions = Vec::new();
        // Open once the port answers: a starting service has no page yet.
        if let (Some(port), true, false) = (card.port, running, matches!(card.state, ServiceState::Starting)) {
            actions.push(
                action(ElementId::NamedInteger("tool-card-service-open".into(), ix as u64), "Open", t)
                    .on_click(move |_, _, cx| crate::automation::open_url(&format!("http://localhost:{port}"), cx))
                    .into_any_element(),
            );
        }
        if live.is_some() {
            let pid = card.pid;
            actions.push(
                action(ElementId::NamedInteger("tool-card-service-logs".into(), ix as u64), "Logs", t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let workspace = this.deps.workspace.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = workspace.update(cx, |workspace, cx| workspace.show_service(pid, window, cx));
                        });
                    }))
                    .into_any_element(),
            );
        }
        if running {
            let pid = card.pid;
            actions.push(
                action(ElementId::NamedInteger("tool-card-service-stop".into(), ix as u64), "Stop", t)
                    .on_click(move |_, _, cx| {
                        if let Some(feed) = tool_watch::service_tabs(cx).read(cx).find(pid) {
                            cx.background_executor().spawn(async move { feed.stop() }).detach();
                        }
                    })
                    .into_any_element(),
            );
        }
        (body, Foot { note: note.into(), actions })
    }

    // ------------------------------------------------------------ build

    fn build_body(&self, ix: usize, card: &BuildCard, t: &Tokens, cx: &Context<Self>) -> (Option<AnyElement>, Foot) {
        let mut rows: Vec<AnyElement> = Vec::new();
        for (n, failure) in card.failures.iter().take(LIST_ROWS).enumerate() {
            let place = failure.location.clone();
            let shown = place.as_ref().map(|place| self.shown_place(&Place { col: 0, ..place.clone() }));
            let mut detail = Vec::new();
            if let Some(expected) = &failure.expected {
                detail.push(format!("expected {}", clip(expected, 40)));
            }
            if let Some(actual) = &failure.actual {
                detail.push(format!("got {}", clip(actual, 40)));
            }
            rows.push(
                v_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .id(ElementId::NamedInteger("tool-card-failure".into(), ((ix as u64) << 8) | n as u64))
                            .w_full()
                            .min_w_0()
                            .gap(px(8.))
                            .when_some(place, |this, place| {
                                this.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_place(&place, window, cx)))
                            })
                            .child(Icon::new(IconName::X).size(px(12.)).text_color(t.danger))
                            .child(div().flex_none().max_w(px(300.)).overflow_hidden().text_ellipsis().whitespace_nowrap().font_family(t.mono_font.clone()).text_size(px(12.5)).text_color(t.text).child(failure.name.clone()))
                            .children(shown.map(|shown| div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().pl(px(12.)).text_size(px(12.)).text_color(t.text_muted).child(shown))),
                    )
                    .when(!failure.message.is_empty() || !detail.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .ml(px(20.))
                                .px(px(12.))
                                .py(px(8.))
                                .gap(px(3.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(t.danger.opacity(0.3))
                                .bg(t.danger.opacity(0.07))
                                .font_family(t.mono_font.clone())
                                .text_size(px(12.))
                                .children(failure.message.lines().map(|line| div().text_color(t.text).child(SharedString::from(line.to_owned()))))
                                .when(!detail.is_empty(), |this| this.child(div().text_color(t.danger).child(detail.join("   ")))),
                        )
                    })
                    .into_any_element(),
            );
        }
        let failures_shown = rows.len();
        let diagnostics_shown = card.diagnostics.len().min(LIST_ROWS.saturating_sub(failures_shown).max(2));
        for (n, diagnostic) in card.diagnostics.iter().take(diagnostics_shown).enumerate() {
            rows.push(self.diagnostic_row(("tool-card-build-diagnostic", ix, n), diagnostic, t, cx));
        }
        let more = (card.failed as usize).saturating_sub(failures_shown)
            + ((card.errors + card.warnings) as usize).saturating_sub(diagnostics_shown);
        if more > 0 {
            rows.push(div().text_size(px(12.)).text_color(t.text_muted).child(format!("{more} more in Build and Problems")).into_any_element());
        }
        if rows.is_empty() {
            let line = match card.state {
                BuildState::Running if card.passed > 0 => format!("{} so far", plural(card.passed, "test passed", "tests passed")),
                BuildState::Running => "Running…".to_owned(),
                BuildState::Passed if card.job == BuildJob::Test => format!("All {} passed", plural(card.passed, "test", "tests")),
                BuildState::Passed => "No errors or warnings".to_owned(),
                _ => String::new(),
            };
            if !line.is_empty() {
                rows.push(div().text_size(px(12.5)).text_color(t.text_secondary).child(line).into_any_element());
            }
        }
        let body = (!rows.is_empty()).then(|| v_flex().w_full().gap(px(12.)).children(rows).into_any_element());
        let mut note = Vec::new();
        if let Some(duration) = card.duration {
            note.push(format_duration(Duration::from_secs_f64(duration)).to_string());
        }
        if card.watched {
            note.push("shown in Build and Problems".to_owned());
        }
        let mut actions = Vec::new();
        if let (Some(project), false, false) = (card.tests.clone(), card.failures.is_empty(), card.state == BuildState::Running) {
            let ids: Vec<String> = card.failures.iter().map(|failure| failure.id.clone()).collect();
            actions.push(
                action(ElementId::NamedInteger("tool-card-rerun".into(), ix as u64), "Rerun failed", t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let workspace = this.deps.workspace.clone();
                        let request = crate::panes::tests::store::Request::Cases(project.clone(), ids.clone());
                        window.defer(cx, move |window, cx| {
                            let _ = workspace.update(cx, |workspace, cx| workspace.run_tests(request, window, cx));
                        });
                    }))
                    .into_any_element(),
            );
        }
        if !card.diagnostics.is_empty() || !card.failures.is_empty() {
            actions.push(problems_action(("tool-card-build-problems", ix), t));
        }
        (body, Foot { note: note.join(" · ").into(), actions })
    }

    /// A diagnostic: its severity's icon, where (a click opens it there),
    /// and what.
    fn diagnostic_row(&self, id: (&'static str, usize, usize), diagnostic: &CardDiagnostic, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let (icon, color, word) = match diagnostic.severity {
            Severity::Error => (IconName::CircleX, t.danger, "error"),
            Severity::Warning => (IconName::CircleAlert, t.warning, "warning"),
            Severity::Info => (IconName::Info, t.text_muted, "info"),
        };
        let place = diagnostic.location.clone();
        let shown = place.as_ref().map(|place| self.shown_place(place));
        h_flex()
            .id(ElementId::NamedInteger(id.0.into(), ((id.1 as u64) << 8) | id.2 as u64))
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .when_some(place, |this, place| {
                this.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_place(&place, window, cx)))
            })
            .child(Icon::new(icon).size(px(13.)).text_color(color))
            .children(shown.map(|shown| div().flex_none().font_family(t.mono_font.clone()).text_size(px(12.5)).text_color(t.text).child(shown)))
            .child(
                div()
                    .min_w_0()
                    .pl(px(12.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(format!("{word} · {}", diagnostic.message)),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ lsp

    fn lsp_body(&self, ix: usize, card: &LspCard, t: &Tokens, cx: &Context<Self>) -> (Option<AnyElement>, Foot) {
        match card {
            LspCard::Rename { server, files, .. } => {
                let rows = files.iter().take(LIST_ROWS).map(|file| {
                    h_flex()
                        .w_full()
                        .gap(px(16.))
                        .child(div().flex_none().w(px(180.)).overflow_hidden().text_ellipsis().whitespace_nowrap().font_family(t.mono_font.clone()).text_size(px(12.5)).text_color(t.text).child(self.shown_path(&file.path)))
                        .child(super::cards::counts(file.added as usize, file.removed as usize, t))
                });
                let review = action(ElementId::NamedInteger("tool-card-review".into(), ix as u64), "Review changes →", t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.review_card_edits(ix, window, cx)))
                    .into_any_element();
                (
                    Some(v_flex().w_full().gap(px(6.)).children(rows).into_any_element()),
                    Foot { note: format!("{server} · the edits are in Changes").into(), actions: vec![review] },
                )
            }
            LspCard::References { server, total, files, refs, .. } => {
                let rows = refs.iter().take(LIST_ROWS * 2).enumerate().map(|(n, reference)| {
                    let place = Place { path: reference.path.clone(), line: reference.line, col: 0 };
                    let name = reference.path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                    h_flex()
                        .id(ElementId::NamedInteger("tool-card-reference".into(), ((ix as u64) << 8) | n as u64))
                        .w_full()
                        .min_w_0()
                        .gap(px(16.))
                        .cursor_pointer()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_place(&place, window, cx)))
                        .child(div().flex_none().w(px(120.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(t.accent).child(format!("{name}:{}", reference.line)))
                        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(t.text).child(reference.text.clone()))
                });
                let more = (*total as usize).saturating_sub(refs.len().min(LIST_ROWS * 2));
                let note = match more {
                    0 => format!("{server} · {} in {}", plural(*total, "reference", "references"), plural(*files, "file", "files")),
                    more => format!("{server} · {more} more of {} in {}", total, plural(*files, "file", "files")),
                };
                (Some(v_flex().w_full().gap(px(5.)).children(rows).into_any_element()), Foot { note: note.into(), actions: Vec::new() })
            }
            LspCard::Diagnostics { server, rows, errors, warnings, .. } => {
                let shown: Vec<AnyElement> = rows
                    .iter()
                    .take(LIST_ROWS)
                    .enumerate()
                    .map(|(n, diagnostic)| self.diagnostic_row(("tool-card-lsp-diagnostic", ix, n), diagnostic, t, cx))
                    .collect();
                let body = if shown.is_empty() {
                    div().text_size(px(12.5)).text_color(t.text_secondary).child("No errors or warnings").into_any_element()
                } else {
                    v_flex().w_full().gap(px(8.)).children(shown).into_any_element()
                };
                let actions = if errors + warnings > 0 { vec![problems_action(("tool-card-lsp-problems", ix), t)] } else { Vec::new() };
                (Some(body), Foot { note: server.clone().into(), actions })
            }
        }
    }

    /// The Changes view on the edits card `ix`'s call made (a rename's
    /// files).
    fn review_card_edits(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let numbers: Vec<usize> = {
            let read = session.read(cx);
            (ix..read.items().len())
                .take_while(|at| *at == ix || self.shapes.get(*at) == Some(&super::turns::Shape::Covered))
                .filter_map(|at| crate::changes::edit_number(read, at))
                .collect()
        };
        let (Some(first), Some(last)) = (numbers.iter().min().copied(), numbers.iter().max().copied()) else { return };
        let workspace = self.deps.workspace.clone();
        let span = crate::changes::Span::Edits { first, last };
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_changes(session, crate::changes::Who::Lead, span, window, cx));
        });
    }

    // ------------------------------------------------------------ web

    fn web_body(&self, ix: usize, card: &WebCard, t: &Tokens) -> (Option<AnyElement>, Foot) {
        match card {
            WebCard::Search { answer, sources, model, cost, .. } => {
                let chips = sources.iter().take(SOURCES).enumerate().map(|(n, source)| {
                    let url = source.url.clone();
                    div()
                        .id(ElementId::NamedInteger("tool-card-source".into(), ((ix as u64) << 8) | n as u64))
                        .flex_none()
                        .max_w(px(280.))
                        .px(px(9.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .bg(t.pill_bg)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(12.))
                        .text_color(t.text_secondary)
                        .cursor_pointer()
                        .on_click(move |_, _, cx| crate::automation::open_url(&url, cx))
                        .child(format!("[{}] {}", n + 1, short_url(&source.url)))
                });
                let urls: Vec<String> = sources.iter().take(SOURCES).map(|source| source.url.clone()).collect();
                let body = v_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(div().text_size(px(13.5)).line_height(px(20.)).text_color(t.text).child(clip(answer, 600)))
                    .when(!sources.is_empty(), |this| this.child(h_flex().flex_wrap().gap(px(8.)).children(chips)));
                let actions = if urls.is_empty() {
                    Vec::new()
                } else {
                    vec![
                        action(ElementId::NamedInteger("tool-card-sources".into(), ix as u64), "Open sources →", t)
                            .on_click(move |_, _, cx| {
                                for url in &urls {
                                    crate::automation::open_url(url, cx);
                                }
                            })
                            .into_any_element(),
                    ]
                };
                let who = searcher_name(model);
                let note = if *cost > 0. { format!("{who} searched · {}", format_cost(*cost)) } else { format!("{who} searched") };
                (Some(body.into_any_element()), Foot { note: note.into(), actions })
            }
            WebCard::Fetch { url, status, kind, title, quote, .. } => {
                let body = (title.is_some() || quote.is_some()).then(|| {
                    v_flex()
                        .w_full()
                        .gap(px(4.))
                        .children(title.clone().map(|title| div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title)))
                        .children(quote.clone().map(|quote| div().text_size(px(13.)).text_color(t.text_secondary).child(format!("“{quote}”"))))
                        .into_any_element()
                });
                let page = url.clone();
                let open = action(ElementId::NamedInteger("tool-card-page".into(), ix as u64), "Open page →", t)
                    .on_click(move |_, _, cx| crate::automation::open_url(&page, cx))
                    .into_any_element();
                (body, Foot { note: format!("{kind} · HTTP {status}").into(), actions: vec![open] })
            }
        }
    }

    // ------------------------------------------------------------ edit

    /// Per file its path and what the call did there, then the lines it
    /// took out and put in, up to [`EDIT_LINES`] for the whole card.
    fn edit_body(&self, card: &EditCard, t: &Tokens) -> (Option<AnyElement>, Foot) {
        let shown = edit_shown(card, EDIT_LINES);
        let files = shown.files.iter().map(|(file, lines)| {
            let header = h_flex()
                .w_full()
                .min_w_0()
                .gap(px(10.))
                .child(
                    div()
                        .flex_none()
                        .max_w(px(420.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.5))
                        .text_color(t.text)
                        .child(self.shown_path(Path::new(&file.path))),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(file.action.clone()),
                );
            v_flex()
                .w_full()
                .gap(px(6.))
                .child(header)
                .when(!lines.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .w_full()
                            .py(px(4.))
                            .rounded(px(6.))
                            .overflow_hidden()
                            .bg(t.well_bg)
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .children(lines.iter().map(|line| edit_line(*line, t))),
                    )
                })
        });
        let more = edit_more(shown.more_lines, shown.more_files)
            .map(|more| div().text_size(px(12.)).text_color(t.text_muted).child(more));
        let body = (!shown.files.is_empty())
            .then(|| v_flex().w_full().gap(px(12.)).children(files).children(more).into_any_element());
        let actions = if card.legacy { vec![neutral_pill("older format".into(), t).into_any_element()] } else { Vec::new() };
        (body, Foot { note: edit_note(card).into(), actions })
    }
}

// ---------------------------------------------------------------- heads

fn debug_head(card: &DebugCard, t: &Tokens) -> Head {
    let pill = match card.state {
        DebugState::Starting => Pill::tone("starting", t.accent),
        DebugState::Running => Pill::tone("running", t.accent),
        DebugState::Paused => Pill::tone("paused", t.warning),
        DebugState::Ended => Pill::neutral("ended"),
    };
    Head { icon: IconName::Bug, title: "Debugging".into(), subtitle: clip(&card.program, SUBTITLE_CHARS), pill, running: false }
}

/// The state a service's card shows now. `shown` is what its call found;
/// while the service runs, whether it waits for someone (`waits`) is its
/// own to say: a card that read "waiting for input" does until the answer
/// is sent, and no longer, and so does every other card of that service.
fn service_state_now(shown: ServiceState, live: Option<FeedStatus>, waits: Option<ServiceState>) -> ServiceState {
    if !matches!(live, Some(FeedStatus::Running { .. })) || shown == ServiceState::Starting {
        return shown;
    }
    match (waits, shown) {
        (Some(waits), _) => waits,
        (None, ServiceState::Waiting { .. } | ServiceState::Stalled) => ServiceState::Running,
        (None, shown) => shown,
    }
}

fn service_head(card: &ServiceCard, live: Option<FeedStatus>, t: &Tokens) -> Head {
    let ready = card.ready_in.map(|ready| format_duration(Duration::from_secs_f64(ready)));
    let pill = match (live, &card.state) {
        (Some(FeedStatus::Stopped { .. }), _) => Pill::neutral("stopped"),
        (Some(FeedStatus::Exited { code: Some(code), .. }), _) if code != 0 => Pill::tone(format!("exited {code}"), t.danger),
        (Some(FeedStatus::Exited { .. }), _) => Pill::neutral("exited"),
        (_, ServiceState::Starting) => Pill::tone("starting", t.accent),
        // Gone with its chat.
        (None, ServiceState::Ready | ServiceState::Running | ServiceState::NotReady | ServiceState::Waiting { .. } | ServiceState::Stalled) => {
            Pill::neutral("ended")
        }
        (None, ServiceState::ServesError { .. }) => Pill::neutral("ended"),
        (_, ServiceState::Ready) => {
            let mut label = "ready".to_owned();
            if let Some(port) = card.port {
                label.push_str(&format!(" :{port}"));
            }
            if let Some(ready) = ready {
                label.push_str(&format!(" · {ready}"));
            }
            Pill::tone(label, t.git_added)
        }
        (_, ServiceState::Running) => Pill::tone("running", t.git_added),
        (_, ServiceState::NotReady) => Pill::tone("not ready", t.warning),
        // It stopped for a person: the last line of its log is what it asks.
        (_, ServiceState::Waiting { on }) => Pill::tone(format!("waiting for {on}"), t.warning),
        (_, ServiceState::Stalled) => Pill::tone("stalled", t.warning),
        // It runs, and its first page is an error.
        (_, ServiceState::ServesError { status }) => Pill::tone(format!("serves {status}"), t.danger),
        (_, ServiceState::Exited { code: Some(code) }) if *code != 0 => Pill::tone(format!("exited {code}"), t.danger),
        (_, ServiceState::Exited { .. }) => Pill::neutral("exited"),
        (_, ServiceState::Stopped) => Pill::neutral("stopped"),
    };
    let subtitle = format!("{} · {}", card.name, card.command);
    Head { icon: IconName::Server, title: "Service".into(), subtitle: clip(&subtitle, SUBTITLE_CHARS), pill, running: false }
}

fn build_head(card: &BuildCard, t: &Tokens) -> Head {
    let title = match card.job {
        BuildJob::Test => "Tests",
        BuildJob::Build => "Build",
        BuildJob::Check => "Check",
    };
    let mut counts = Vec::new();
    if card.failed > 0 {
        counts.push(format!("{} failed", card.failed));
    }
    if card.passed > 0 {
        counts.push(format!("{} passed", card.passed));
    }
    if counts.is_empty() && card.errors > 0 {
        counts.push(plural(card.errors, "error", "errors"));
    }
    if counts.is_empty() && card.warnings > 0 {
        counts.push(plural(card.warnings, "warning", "warnings"));
    }
    let counted = counts.join(" · ");
    let pill = match card.state {
        BuildState::Running if counted.is_empty() => Pill::tone("running", t.accent),
        BuildState::Running => Pill::tone(counted, t.accent),
        BuildState::Passed if counted.is_empty() => Pill::tone("passed", t.git_added),
        BuildState::Passed if card.errors + card.failed == 0 && card.passed == 0 => Pill::tone(counted, t.warning),
        BuildState::Passed => Pill::tone(counted, t.git_added),
        BuildState::Failed if counted.is_empty() => Pill::tone("failed", t.danger),
        BuildState::Failed => Pill::tone(counted, t.danger),
        BuildState::TimedOut => Pill::tone("timed out", t.warning),
        BuildState::Stopped => Pill::neutral("stopped"),
    };
    let icon = if card.job == BuildJob::Test { IconName::FlaskConical } else { IconName::Hammer };
    Head { icon, title: title.into(), subtitle: clip(&shown_command(&card.command), SUBTITLE_CHARS), pill, running: false }
}

fn lsp_head(card: &LspCard, t: &Tokens) -> Head {
    match card {
        LspCard::Rename { from, to, edits, files, .. } => Head {
            icon: IconName::Braces,
            title: "Renamed".into(),
            subtitle: clip(&format!("{from} → {to}"), SUBTITLE_CHARS),
            pill: Pill::neutral(format!("{} · {}", plural(*edits, "edit", "edits"), plural(files.len() as u32, "file", "files"))),
            running: false,
        },
        LspCard::References { symbol, total, files, .. } => Head {
            icon: IconName::Braces,
            title: "References".into(),
            subtitle: clip(symbol, SUBTITLE_CHARS),
            pill: Pill::neutral(format!("{total} in {}", plural(*files, "file", "files"))),
            running: false,
        },
        LspCard::Diagnostics { path, errors, warnings, .. } => {
            let scope = path.as_ref().and_then(|path| path.file_name()).map_or_else(|| "workspace".to_owned(), |name| name.to_string_lossy().into_owned());
            let counted = [(*errors, "error", "errors"), (*warnings, "warning", "warnings")]
                .into_iter()
                .filter(|(count, ..)| *count > 0)
                .map(|(count, one, many)| plural(count, one, many))
                .collect::<Vec<_>>()
                .join(" · ");
            let pill = match (errors, warnings) {
                (0, 0) => Pill::tone("no problems", t.git_added),
                (0, _) => Pill::tone(counted, t.warning),
                _ => Pill::tone(counted, t.danger),
            };
            Head { icon: IconName::CircleAlert, title: "Diagnostics".into(), subtitle: scope.into(), pill, running: false }
        }
    }
}

fn web_head(card: &WebCard, t: &Tokens) -> Head {
    match card {
        WebCard::Search { query, sources, .. } => Head {
            icon: IconName::Globe,
            title: "Searched the web".into(),
            subtitle: clip(query, SUBTITLE_CHARS),
            pill: Pill::neutral(plural(sources.len() as u32, "source", "sources")),
            running: false,
        },
        WebCard::Fetch { url, status, kind, size, .. } => {
            let pill = if *status >= 400 {
                Pill::tone(format!("HTTP {status}"), t.danger)
            } else if kind == "image" {
                Pill::neutral(format_bytes(*size))
            } else {
                Pill::neutral(format!("{} chars", super::format_count(*size)))
            };
            Head { icon: IconName::Globe, title: "Fetched".into(), subtitle: clip(&short_url(url), SUBTITLE_CHARS), pill, running: false }
        }
    }
}

fn edit_head(card: &EditCard, shown: impl Fn(&str) -> String) -> Head {
    let paths: Vec<String> = card.files.iter().map(|file| shown(&file.path)).collect();
    Head {
        icon: IconName::FilePen,
        title: "Edited".into(),
        subtitle: clip(&edit_subtitle(&paths), SUBTITLE_CHARS),
        pill: Pill::neutral(edit_pill(card)),
        running: false,
    }
}

/// `src/a.rs`, or `src/a.rs +2 more` for three files.
fn edit_subtitle(paths: &[String]) -> String {
    match paths {
        [] => String::new(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} +{} more", rest.len()),
    }
}

/// `2 files · 3 changes`; `1 file` for a delete or a move, which changes no
/// lines.
fn edit_pill(card: &EditCard) -> String {
    let files = plural(card.files.len() as u32, "file", "files");
    let changes: usize = card.files.iter().map(|file| file.hunks.len()).sum();
    match changes {
        0 => files,
        changes => format!("{files} · {}", plural(changes as u32, "change", "changes")),
    }
}

/// `3 lines added · 1 removed`; empty when no line changed.
fn edit_note(card: &EditCard) -> String {
    let hunks = card.files.iter().flat_map(|file| &file.hunks);
    let (added, removed) = hunks.fold((0, 0), |(added, removed), hunk| (added + hunk.added.len(), removed + hunk.removed.len()));
    match (added as u32, removed as u32) {
        (0, 0) => String::new(),
        (added, 0) => format!("{} added", plural(added, "line", "lines")),
        (0, removed) => format!("{} removed", plural(removed, "line", "lines")),
        (added, removed) => format!("{} added · {removed} removed", plural(added, "line", "lines")),
    }
}

/// A changed line of an edit card, or the gap between two changes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum EditLine<'a> {
    Removed(&'a str),
    Added(&'a str),
    Gap,
}

/// What an edit card shows: the files it reaches before its line budget is
/// spent, each with its lines, and how many lines and files it leaves out.
#[derive(Debug, Default, PartialEq)]
struct EditShown<'a> {
    files: Vec<(&'a EditCardFile, Vec<EditLine<'a>>)>,
    more_lines: usize,
    more_files: usize,
}

/// The first `budget` changed lines of `card`, in order; a file whose turn
/// comes after the budget is spent isn't shown at all.
fn edit_shown(card: &EditCard, budget: usize) -> EditShown<'_> {
    let mut shown = EditShown::default();
    let mut left = budget;
    for file in &card.files {
        if left == 0 {
            shown.more_files += 1;
            shown.more_lines += file.hunks.iter().map(|hunk| hunk.removed.len() + hunk.added.len()).sum::<usize>();
            continue;
        }
        let mut lines = Vec::new();
        for hunk in &file.hunks {
            let changed = hunk
                .removed
                .iter()
                .map(|line| EditLine::Removed(line.as_str()))
                .chain(hunk.added.iter().map(|line| EditLine::Added(line.as_str())));
            let mut first = true;
            for line in changed {
                if left == 0 {
                    shown.more_lines += 1;
                    continue;
                }
                if first && !lines.is_empty() {
                    lines.push(EditLine::Gap);
                }
                first = false;
                lines.push(line);
                left -= 1;
            }
        }
        shown.files.push((file, lines));
    }
    shown
}

/// `… 12 more lines`, `… 3 more lines · 2 more files`.
fn edit_more(lines: usize, files: usize) -> Option<String> {
    let lines = (lines > 0).then(|| plural(lines as u32, "more line", "more lines"));
    let files = (files > 0).then(|| plural(files as u32, "more file", "more files"));
    let parts: Vec<String> = lines.into_iter().chain(files).collect();
    (!parts.is_empty()).then(|| format!("… {}", parts.join(" · ")))
}

/// A removed (red, `-`) or added (green, `+`) line, tinted as the work log's
/// edit previews are; a gap between two changes is a dim `⋯`.
fn edit_line(line: EditLine<'_>, t: &Tokens) -> AnyElement {
    let (text, sign, color) = match line {
        EditLine::Gap => {
            return div().h(px(EDIT_ROW_HEIGHT)).pl(px(10.)).text_color(t.line_number).child("⋯").into_any_element();
        }
        EditLine::Removed(text) => (text, "-", t.git_deleted),
        EditLine::Added(text) => (text, "+", t.git_added),
    };
    h_flex()
        .w_full()
        .h(px(EDIT_ROW_HEIGHT))
        .bg(color.opacity(0.10))
        .child(div().flex_none().w(px(22.)).pl(px(9.)).text_color(color).child(sign))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pr(px(10.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(t.text)
                .child(clip(text, EDIT_LINE_CHARS)),
        )
        .into_any_element()
}

// ---------------------------------------------------------------- pieces

/// The card itself: white 2% over the transcript, a 13% stroke, radius 12.
fn frame(t: &Tokens) -> Div {
    v_flex().w_full().rounded(px(12.)).bg(t.pill_bg.opacity(0.4)).border_1().border_color(t.border_strong).overflow_hidden()
}

fn footer(foot: Foot, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .h(px(42.))
        .px(px(16.))
        .gap(px(20.))
        .border_t_1()
        .border_color(t.border)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(foot.note),
        )
        .children(foot.actions)
}

/// A clay text button in a card's footer.
fn action(id: ElementId, label: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.text;
    div()
        .id(id)
        .flex_none()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.accent)
        .cursor_pointer()
        .hover(move |this| this.text_color(hover))
        .child(label)
}

fn problems_action(id: (&'static str, usize), t: &Tokens) -> AnyElement {
    action(ElementId::NamedInteger(id.0.into(), id.1 as u64), "Problems →", t)
        .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::ShowProblems), cx))
        .into_any_element()
}

fn tinted_pill(label: SharedString, tone: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(9.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(tone.opacity(0.16))
        .text_size(px(11.5))
        .text_color(tone)
        .child(label)
}

fn neutral_pill(label: SharedString, t: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(9.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(t.pill_bg)
        .text_size(px(11.5))
        .text_color(t.text_secondary)
        .child(label)
}

/// `main.cpp:16`: a stack frame's file name and line.
fn short_place(place: &Place) -> String {
    let name = place.path.file_name().map_or_else(|| place.path.display().to_string(), |name| name.to_string_lossy().into_owned());
    if place.line > 0 { format!("{name}:{}", place.line) } else { name }
}

/// `cargo test --workspace` for the runner's `cargo test --workspace
/// --no-fail-fast --message-format=json-diagnostic-rendered-ansi`: without
/// the flags dove adds to read the output.
fn shown_command(command: &str) -> String {
    let mut shown = Vec::new();
    let mut words = command.split_whitespace();
    while let Some(word) = words.next() {
        match word {
            "--no-fail-fast" => {}
            "--color" | "--status-level" | "--final-status-level" => {
                words.next();
            }
            _ if word.starts_with("--message-format") || word.starts_with("--color=") => {}
            _ => shown.push(word),
        }
    }
    shown.join(" ")
}

/// `nodejs.org/en/about/previous-releases`: a URL without its scheme,
/// `www.` and trailing slash.
fn short_url(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    rest.trim_end_matches('/').to_owned()
}

/// `Haiku` for `anthropic/claude-haiku-4-5`, `Gemini` for `gemini-3-pro`.
fn searcher_name(model: &str) -> String {
    let short = flock::short_model(model);
    let family = short.split(['-', '.']).next().unwrap_or(&short);
    let mut chars = family.chars();
    chars.next().map_or_else(|| "The model".to_owned(), |first| first.to_uppercase().chain(chars).collect())
}

/// A wall-clock time today: `14:02`.
fn clock(time: SystemTime) -> String {
    let local = chrono::DateTime::<chrono::Local>::from(time);
    local.format("%H:%M").to_string()
}

fn format_bytes(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

fn plural(count: u32, one: &str, many: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {many}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn edit_file(path: &str, hunks: Vec<(Vec<&str>, Vec<&str>)>) -> EditCardFile {
        let owned = |lines: Vec<&str>| -> Vec<String> { lines.into_iter().map(str::to_owned).collect() };
        EditCardFile {
            path: path.into(),
            action: "replace".into(),
            hunks: hunks.into_iter().map(|(removed, added)| dove_agents::EditHunk { removed: owned(removed), added: owned(added) }).collect(),
        }
    }

    #[test]
    fn an_edit_card_head_counts_files_and_changes() {
        let card = EditCard {
            files: vec![
                edit_file("src/a.rs", vec![(vec!["a"], vec!["b"]), (vec![], vec!["c"])]),
                edit_file("src/b.rs", vec![(vec!["d"], vec![])]),
            ],
            legacy: false,
        };
        assert_eq!(edit_pill(&card), "2 files · 3 changes");
        assert_eq!(edit_note(&card), "2 lines added · 2 removed");
        let head = edit_head(&card, str::to_owned);
        assert_eq!(head.subtitle, SharedString::from("src/a.rs +1 more"));
        let moved = EditCard { files: vec![EditCardFile { action: "move → b.rs".into(), ..edit_file("a.rs", Vec::new()) }], legacy: true };
        assert_eq!(edit_pill(&moved), "1 file");
        assert_eq!(edit_note(&moved), "");
        assert_eq!(edit_subtitle(&["a.rs".to_owned()]), "a.rs");
    }

    #[test]
    fn an_edit_card_shows_its_first_lines_and_counts_the_rest() {
        let card = EditCard {
            files: vec![
                edit_file("a.rs", vec![(vec!["1", "2"], vec!["3"]), (vec!["4"], vec!["5", "6"])]),
                edit_file("b.rs", vec![(vec!["7"], vec!["8"])]),
                edit_file("c.rs", Vec::new()),
            ],
            legacy: false,
        };
        let shown = edit_shown(&card, 4);
        assert_eq!(shown.files.len(), 1);
        let lines = &shown.files[0].1;
        assert_eq!(
            lines,
            &[EditLine::Removed("1"), EditLine::Removed("2"), EditLine::Added("3"), EditLine::Gap, EditLine::Removed("4")]
        );
        assert_eq!((shown.more_lines, shown.more_files), (4, 2));
        assert_eq!(edit_more(shown.more_lines, shown.more_files).as_deref(), Some("… 4 more lines · 2 more files"));
        let whole = edit_shown(&card, EDIT_LINES);
        assert_eq!((whole.files.len(), whole.more_lines, whole.more_files), (3, 0, 0));
        assert_eq!(edit_more(0, 0), None);
        assert_eq!(edit_more(1, 0).as_deref(), Some("… 1 more line"));
    }

    #[test]
    fn urls_and_models_read_short() {
        assert_eq!(short_url("https://www.nodejs.org/en/about/previous-releases/"), "nodejs.org/en/about/previous-releases");
        assert_eq!(short_url("http://127.0.0.1:8080/"), "127.0.0.1:8080");
        assert_eq!(searcher_name("anthropic/claude-haiku-4-5"), "Haiku");
        assert_eq!(searcher_name("google/gemini-3-pro"), "Gemini");
        assert_eq!(short_place(&Place { path: "C:/x/main.cpp".into(), line: 16, col: 3 }), "main.cpp:16");
    }

    #[test]
    fn a_test_command_drops_the_flags_dove_reads_it_with() {
        assert_eq!(
            shown_command("cargo test --workspace --no-fail-fast --message-format=json-diagnostic-rendered-ansi"),
            "cargo test --workspace"
        );
        assert_eq!(shown_command("cargo nextest run --color never --status-level all"), "cargo nextest run");
    }

    #[test]
    fn a_ready_service_pill_says_its_port_and_time() {
        let t = Tokens::dusk();
        let card = ServiceCard {
            name: "counter".into(),
            command: "node server.js".into(),
            cwd: "C:/p".into(),
            pid: 1,
            state: ServiceState::Ready,
            port: Some(4321),
            ready_in: Some(0.7),
            log: Vec::new(),
            started_at: 0,
            ran_for: None,
        };
        let running = Some(FeedStatus::Running { up: Duration::from_secs(72) });
        let head = service_head(&card, running, &t);
        assert_eq!(head.pill.map(|pill| pill.label), Some("ready :4321 · 700ms".into()));
        assert_eq!(head.subtitle, SharedString::from("counter · node server.js"));
        let gone = service_head(&card, None, &t);
        assert_eq!(gone.pill.map(|pill| pill.label), Some("ended".into()), "its chat ended, and so did it");
    }

    /// A service that stopped for a person says so while it runs: it is
    /// not "running", and once it ended, how it ended is what counts.
    #[test]
    fn a_service_waiting_for_someone_says_what_for() {
        let t = Tokens::dusk();
        let card = |state| ServiceCard {
            name: "deploy".into(),
            command: "./deploy.sh".into(),
            cwd: "C:/p".into(),
            pid: 1,
            state,
            port: None,
            ready_in: None,
            log: vec!["Continue? [y/N]".into()],
            started_at: 0,
            ran_for: None,
        };
        let label = |state, live| service_head(&card(state), live, &t).pill.map(|pill| pill.label);
        let running = Some(FeedStatus::Running { up: Duration::from_secs(9) });
        let asked = ServiceState::Waiting { on: "input".into() };
        assert_eq!(label(asked.clone(), running), Some("waiting for input".into()));
        assert_eq!(label(ServiceState::Stalled, running), Some("stalled".into()));
        let exited = Some(FeedStatus::Exited { code: Some(0), after: Duration::from_secs(12) });
        assert_eq!(label(asked.clone(), exited), Some("exited".into()), "answered since, and done");
        assert_eq!(label(asked.clone(), None), Some("ended".into()));

        // The card of an earlier call follows its service: answered, it
        // runs again; asked later, the card of its start says so too.
        let now = service_state_now;
        assert_eq!(now(asked.clone(), running, Some(asked.clone())), asked, "still waiting");
        assert_eq!(now(asked.clone(), running, None), ServiceState::Running, "the answer was sent");
        assert_eq!(now(ServiceState::Stalled, running, None), ServiceState::Running, "it printed again");
        assert_eq!(now(ServiceState::Ready, running, Some(asked.clone())), asked, "it asked after it was ready");
        assert_eq!(now(ServiceState::Ready, running, None), ServiceState::Ready);
        assert_eq!(now(ServiceState::Starting, running, Some(asked.clone())), ServiceState::Starting, "its start is still under way");
        assert_eq!(now(asked.clone(), exited, None), asked, "an ended service's card is the feed's to label");
    }

    /// A server that is up and serves an error says so on its card.
    #[test]
    fn a_service_that_serves_an_error_says_its_status() {
        let t = Tokens::dusk();
        let card = ServiceCard {
            name: "web".into(),
            command: "node server.js".into(),
            cwd: "C:/p".into(),
            pid: 1,
            state: ServiceState::ServesError { status: 500 },
            port: Some(3000),
            ready_in: None,
            log: vec!["listening on 3000".into()],
            started_at: 0,
            ran_for: None,
        };
        let label = |live| service_head(&card, live, &t).pill.map(|pill| pill.label);
        assert_eq!(label(Some(FeedStatus::Running { up: Duration::from_secs(2) })), Some("serves 500".into()));
        assert_eq!(label(Some(FeedStatus::Stopped { after: Duration::from_secs(9) })), Some("stopped".into()));
        assert_eq!(label(None), Some("ended".into()));
    }

    #[test]
    fn a_failed_test_run_pill_counts_failures_first() {
        let t = Tokens::dusk();
        let card = BuildCard {
            job: BuildJob::Test,
            command: "cargo test".into(),
            state: BuildState::Failed,
            passed: 12,
            failed: 1,
            skipped: 0,
            failures: Vec::new(),
            diagnostics: Vec::new(),
            errors: 0,
            warnings: 1,
            duration: Some(4.2),
            watched: true,
            tests: None,
        };
        let head = build_head(&card, &t);
        assert_eq!(head.title, SharedString::from("Tests"));
        let pill = head.pill.unwrap();
        assert_eq!((pill.label, pill.tone), ("1 failed · 12 passed".into(), Some(t.danger)));
    }
}
