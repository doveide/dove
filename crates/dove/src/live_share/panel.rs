//! The Team block: the Live Share session (its link, Stop or Leave, who's
//! asking to join), the people in it with their work and agents, the
//! conflicts predicted between their work and this dove's, and the health
//! check.

use std::time::{Duration, Instant};

use dove_agent::team::{predict::Region, state::Overlap};
use dove_share::Role;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Live, LiveShare, Mate, State, TEAMMATE_STEPS,
    health::{self, PeerLink},
};
use crate::{
    panes::{PaneDeps, file_icon, problems::tile},
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.team";

/// Lines of each side a conflict shows.
const EXCERPT_LINES: usize = 4;

pub struct TeamPanel {
    focus_handle: FocusHandle,
    service: Option<Entity<LiveShare>>,
    /// The `checked_at` timestamp and relative-time bucket last painted by the
    /// Health footer, so the panel repaints only when `"Checked {ago}"` text
    /// actually changes.
    checked_age: Option<(Instant, u64)>,
    age_tick: Option<Task<()>>,
    _subscription: Option<Subscription>,
}

impl TeamPanel {
    pub fn new(_: PaneDeps, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let service = super::service(cx);
        let subscription = service.as_ref().map(|service| {
            cx.observe(service, |this, _, cx| {
                this.sync_age_tick(cx);
                cx.notify();
            })
        });
        let mut panel = Self { focus_handle: cx.focus_handle(), service, checked_age: None, age_tick: None, _subscription: subscription };
        panel.sync_age_tick(cx);
        panel
    }

    fn checked_at(&self, cx: &App) -> Option<Instant> {
        self.service.as_ref().and_then(|service| match service.read(cx).state() {
            State::On(live) if !live.checking => live.checked_at,
            _ => None,
        })
    }

    fn sync_age_tick(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.checked_at(cx) else {
            self.checked_age = None;
            self.age_tick = None;
            return;
        };
        self.checked_age = Some((at, ago_bucket(at.elapsed())));
        if self.age_tick.is_none() {
            self.age_tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(super::TICK).await;
                    if !this.update(cx, |this, cx| this.refresh_checked_age(cx)).unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
    }

    fn refresh_checked_age(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.checked_at(cx) else {
            self.checked_age = None;
            self.age_tick = None;
            return false;
        };
        let next = (at, ago_bucket(at.elapsed()));
        if self.checked_age != Some(next) {
            self.checked_age = Some(next);
            cx.notify();
        }
        true
    }
}

/// A section's muted label.
fn label(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().px(px(4.)).text_size(t.row_size).font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child(text.into())
}

/// The rounded box a section's rows sit in.
fn card(t: &Tokens) -> Div {
    v_flex().w_full().rounded(px(10.)).bg(t.raised_bg.opacity(0.5)).border_1().border_color(t.border).overflow_hidden()
}

/// A row of a card.
fn row(t: &Tokens) -> Div {
    h_flex().w_full().min_w_0().gap(px(8.)).px(px(10.)).py(px(7.)).border_b_1().border_color(t.border)
}

/// Small muted text.
fn meta(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().min_w_0().text_size(px(11.5)).text_color(t.text_muted).child(text.into())
}

/// A bordered text button.
fn button(id: impl Into<ElementId>, text: &'static str, t: &Tokens, on_click: impl Fn(&mut App) + 'static) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(8.))
        .border_1()
        .border_color(t.border_strong)
        .text_size(px(12.))
        .text_color(t.text_secondary)
        .cursor_pointer()
        .hover(|style| style.bg(t.hover_bg).text_color(t.text))
        .child(text)
        .on_click(move |_, _, cx| on_click(cx))
}

/// A dot and a word on a faint tile of `color`: "direct · 12 ms".
fn chip(text: impl Into<SharedString>, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .px(px(7.))
        .py(px(1.))
        .rounded_full()
        .bg(color.opacity(0.133))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(div().text_size(t.chip_size).text_color(color).child(text.into()))
}

/// A check's mark.
fn mark(mark: health::Mark, t: &Tokens) -> Icon {
    match mark {
        health::Mark::Ok => Icon::new(IconName::CircleCheck).text_color(t.status_done),
        health::Mark::Warn => Icon::new(IconName::TriangleAlert).text_color(t.warning),
        health::Mark::Waiting => Icon::new(IconName::Clock).text_color(t.text_muted),
    }
}

/// "lines 40–52", "line 7", "before line 12".
fn lines(range: &std::ops::Range<usize>) -> String {
    match range.len() {
        0 => format!("before line {}", range.start + 1),
        1 => format!("line {}", range.start + 1),
        _ => format!("lines {}–{}", range.start + 1, range.end),
    }
}

/// The first lines of a side of a conflict, "…" after when there are more.
fn excerpt(text: &str) -> String {
    let mut shown: Vec<&str> = text.lines().take(EXCERPT_LINES).collect();
    if text.lines().nth(EXCERPT_LINES).is_some() {
        shown.push("…");
    }
    if shown.is_empty() { "(nothing)".to_owned() } else { shown.join("\n") }
}

/// Discrete display bucket for [`format_ago`]: changes once per second below
/// 60 s and once per minute from 60 s onward.
fn ago_bucket(elapsed: Duration) -> u64 {
    let secs = elapsed.as_secs();
    if secs < 60 { secs } else { 60 + secs / 60 }
}

/// "12 s ago", "3 min ago".
fn format_ago(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 { format!("{secs} s ago") } else { format!("{} min ago", secs / 60) }
}

/// "12 s ago", "3 min ago".
fn ago(at: Instant) -> String {
    format_ago(at.elapsed())
}

impl TeamPanel {
    /// No session: what Live Share does, and how to start or join one.
    fn render_off(&self, ended: Option<SharedString>, t: &Tokens) -> AnyElement {
        let (title, detail): (SharedString, SharedString) = match ended {
            Some(reason) => ("The Live Share session is over".into(), reason),
            None => (
                "No Live Share session".into(),
                "Work with teammates on this repository: everyone sees each other's changes, and agents coordinate \
                 before changing the same lines."
                    .into(),
            ),
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .p(px(16.))
            .child(Icon::new(IconName::Users).size(px(22.)).text_color(t.text_muted))
            .child(div().text_size(t.row_size).text_color(t.text_secondary).child(title))
            .child(div().max_w(px(320.)).text_center().text_size(px(12.)).text_color(t.text_muted).child(detail))
            .child(
                h_flex()
                    .gap(px(6.))
                    .pt(px(4.))
                    .child(button("team-start", "Start Live Share", t, |cx| super::start(None, cx)))
                    .child(button("team-join", "Join…", t, super::open_join)),
            )
            .into_any_element()
    }

    fn render_starting(&self, role: Role, t: &Tokens) -> AnyElement {
        let text = match role {
            Role::Host => "Starting Live Share…",
            Role::Guest => "Setting out to join…",
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(Icon::new(IconName::Users).size(px(22.)).text_color(t.text_muted))
            .child(div().text_size(t.row_size).text_color(t.text_secondary).child(text))
            .child(button("team-cancel", "Cancel", t, super::stop))
            .into_any_element()
    }

    /// Role, status, link and Stop; the requests waiting for an answer.
    fn render_session(&self, live: &Live, t: &Tokens) -> AnyElement {
        let me = live.session.me();
        let (title, status): (SharedString, Option<SharedString>) = match (live.role(), live.admitted, &live.host) {
            (Role::Host, ..) => ("You're hosting".into(), Some("Teammates join with the link; you let each one in.".into())),
            (Role::Guest, true, Some(host)) => (format!("In {}'s session", host.name).into(), None),
            (Role::Guest, true, None) => ("In the session".into(), None),
            (Role::Guest, false, _) => (
                "Waiting for the host to let you in…".into(),
                Some(format!("Your key is {}: the host sees it in their prompt.", me.id.short()).into()),
            ),
        };
        let stop_label = if live.role() == Role::Host { "Stop" } else { "Leave" };
        let mut card = card(t).child(
            row(t)
                .child(tile(IconName::Users, t.accent))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                        .when_some(status, |this, status| this.child(meta(status, t))),
                )
                .child(button("team-stop", stop_label, t, super::stop)),
        );
        card = card.child(
            row(t)
                .child(meta("You", t))
                .child(div().flex_1())
                .child(div().text_size(px(12.)).text_color(t.text_secondary).child(format!("{} (@{})", me.name, live.my_handle))),
        );
        if let Some(link) = live.link() {
            card = card.child(
                row(t)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(link),
                    )
                    .child(button("team-copy", "Copy link", t, super::copy_link)),
            );
        }
        if let Some(error) = &live.work_error {
            card = card.child(
                row(t)
                    .child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(t.warning))
                    .child(meta(format!("Your work can't be shared: {error}"), t).flex_1()),
            );
        }
        for request in &live.requests {
            let (allow, deny) = (request.id.clone(), request.id.clone());
            let (service_allow, service_deny) = (self.service.clone(), self.service.clone());
            card = card.child(
                row(t)
                    .child(Icon::new(IconName::UserPlus).size(px(14.)).text_color(t.accent))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(12.5)).text_color(t.text).child(format!("{} wants to join", request.name)))
                            .child(meta(format!("Key {}", request.id.short()), t)),
                    )
                    .child(button(SharedString::from(format!("team-allow-{}", request.id)), "Allow", t, move |cx| {
                        if let Some(service) = &service_allow {
                            service.update(cx, |this, cx| this.respond(&allow, true, cx));
                        }
                    }))
                    .child(button(SharedString::from(format!("team-deny-{}", request.id)), "Deny", t, move |cx| {
                        if let Some(service) = &service_deny {
                            service.update(cx, |this, cx| this.respond(&deny, false, cx));
                        }
                    })),
            );
        }
        v_flex().gap(px(6.)).child(label("Session", t)).child(card).into_any_element()
    }

    /// Each teammate: connection, branch, files, and their agents.
    fn render_people(&self, live: &Live, mates: &[Mate], t: &Tokens) -> AnyElement {
        let mine = live.team.as_ref().and_then(|team| team.mine());
        let mut card = card(t);
        if mates.is_empty() {
            let text: SharedString = match (live.role(), live.admitted) {
                (Role::Host, _) => format!("Nobody else yet. {TEAMMATE_STEPS}").into(),
                (Role::Guest, false) => "You'll see everyone once you're in.".into(),
                (Role::Guest, true) => "Nobody else is here.".into(),
            };
            card = card.child(row(t).child(meta(text, t)));
        }
        for mate in mates {
            let connection = match mate.link {
                PeerLink::Measured(link) if link.direct => chip(format!("direct · {} ms", link.rtt_ms), t.status_done, t),
                PeerLink::Measured(link) => chip(format!("relay · {} ms", link.rtt_ms), t.warning, t),
                PeerLink::ViaHost(Some(host_link)) if host_link.direct => chip("via host", t.status_done, t),
                PeerLink::ViaHost(Some(_)) => chip("via host", t.warning, t),
                PeerLink::ViaHost(None) => chip("via host", t.text_muted, t),
                PeerLink::Connecting => chip("connecting", t.text_muted, t),
            };
            let work: SharedString = match mate.work.as_deref() {
                Some(work) => {
                    let mut text = format!("{} · {}", health::branch_line(work), health::count(work.files.len(), "file", "files"));
                    let both = health::both_changed(mine.as_deref(), Some(work));
                    if both > 0 {
                        text.push_str(&format!(" ({both} you changed too)"));
                    }
                    text.into()
                }
                None => "Their work hasn't come yet".into(),
            };
            card = card.child(
                row(t)
                    .items_start()
                    .child(
                        div()
                            .flex_none()
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(t.accent_tint)
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.accent)
                            .child(mate.person.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text)
                                            .child(mate.person.name.clone()),
                                    )
                                    .child(meta(format!("@{}", mate.person.handle), t)),
                            )
                            .child(meta(work, t)),
                    )
                    .child(connection),
            );
            for agent in &mate.agents {
                let mut what = agent.status.clone();
                if let Some(task) = agent.task.as_deref().or(agent.activity.as_deref()) {
                    what.push_str(" · ");
                    what.push_str(task);
                }
                if !agent.files.is_empty() {
                    what.push_str(&format!(" · {}", health::count(agent.files.len(), "file", "files")));
                }
                card = card.child(
                    row(t)
                        .pl(px(40.))
                        .child(Icon::new(IconName::Bot).size(px(13.)).text_color(t.text_muted))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .child(format!("@{}/{}", mate.person.handle, agent.name)),
                        )
                        .child(meta(what, t).flex_1().truncate()),
                );
            }
        }
        v_flex().gap(px(6.)).child(label("People", t)).child(card).into_any_element()
    }

    /// Each predicted conflict: the file, with whom, the lines and both
    /// sides' text.
    fn render_conflicts(&self, conflicts: &[Overlap], t: &Tokens) -> AnyElement {
        let mut card = card(t);
        if conflicts.is_empty() {
            card = card.child(
                row(t)
                    .child(Icon::new(IconName::CircleCheck).size(px(13.)).text_color(t.status_done))
                    .child(meta("No conflicts predicted.", t)),
            );
        }
        for (ix, overlap) in conflicts.iter().enumerate() {
            let with = match &overlap.agent {
                Some(agent) => format!("with {} (@{}/{agent})", overlap.person.name, overlap.person.handle),
                None => format!("with {}", overlap.person.name),
            };
            let path = std::path::Path::new(&overlap.path);
            let mut body = v_flex()
                .id(("team-conflict", ix))
                .w_full()
                .gap(px(4.))
                .px(px(10.))
                .py(px(7.))
                .border_b_1()
                .border_color(t.border)
                .child(
                    h_flex()
                        .gap(px(7.))
                        .min_w_0()
                        .child(file_icon(path, t.text_muted, t).size(px(14.)).flex_none())
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(overlap.path.clone()),
                        )
                        .child(meta(with, t).truncate()),
                )
                .when_some(overlap.task.clone(), |body, task| body.child(meta(format!("Their task: {task}"), t)));
            if overlap.regions.is_empty() {
                body = body.child(meta("The whole file: one of you deleted it, or it can't be compared line by line.", t));
            }
            for region in &overlap.regions {
                body = body.child(self.render_region(region, t));
            }
            card = card.child(body);
        }
        let title = match conflicts.len() {
            0 => "Conflicts".to_owned(),
            n => format!("Conflicts · {n}"),
        };
        v_flex().gap(px(6.)).child(label(title, t)).child(card).into_any_element()
    }

    fn render_region(&self, region: &Region, t: &Tokens) -> Div {
        let side = |name: String, text: &str| {
            v_flex().flex_1().min_w_0().gap(px(2.)).child(meta(name, t)).child(
                div()
                    .p(px(6.))
                    .rounded(px(6.))
                    .bg(t.well_bg)
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_secondary)
                    .overflow_hidden()
                    .child(excerpt(text)),
            )
        };
        h_flex()
            .items_start()
            .gap(px(6.))
            .child(side(format!("Yours, {}", lines(&region.ours)), &region.ours_text))
            .child(side(format!("Theirs, {}", lines(&region.theirs)), &region.theirs_text))
    }

    /// Per teammate, the checks; Check again.
    fn render_health(&self, live: &Live, mates: &[Mate], t: &Tokens) -> AnyElement {
        let mine = live.team.as_ref().and_then(|team| team.mine());
        let my_version = &live.session.me().version;
        let mut card = card(t);
        if mates.is_empty() {
            card = card.child(row(t).child(meta("Checks run when someone joins.", t)));
        }
        for mate in mates {
            card = card.child(
                row(t).child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(mate.person.name.clone())),
            );
            for check in health::checks(my_version, mine.as_deref(), &mate.facts()) {
                card = card.child(
                    row(t)
                        .pl(px(18.))
                        .py(px(5.))
                        .child(mark(check.mark, t).size(px(13.)).flex_none())
                        .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(t.text_secondary).child(check.text)),
                );
            }
        }
        let status = if live.checking {
            "Checking…".to_owned()
        } else {
            live.checked_at.map_or_else(|| "Not checked yet".to_owned(), |at| format!("Checked {}", ago(at)))
        };
        let service = self.service.clone();
        let footer = h_flex().w_full().px(px(10.)).py(px(7.)).gap(px(8.)).child(meta(status, t).flex_1()).when(live.admitted, |footer| {
            footer.child(button("team-check", "Check again", t, move |cx| {
                if let Some(service) = &service {
                    service.update(cx, |this, cx| this.check_now(cx));
                }
            }))
        });
        let card = if mates.is_empty() { card } else { card.child(footer) };
        v_flex().gap(px(6.)).child(label("Health", t)).child(card).into_any_element()
    }
}

impl EventEmitter<PanelEvent> for TeamPanel {}

impl Focusable for TeamPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TeamPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for TeamPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Team".into())
    }

    /// The tile, "Team" and, in a session, how many are in it.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = self.service.as_ref().and_then(|service| match service.read(cx).state() {
            State::On(live) => Some(live.persons.len() + 1),
            _ => None,
        });
        h_flex().gap(px(8.)).child(tile(IconName::Users, t.accent)).child("Team").when_some(count, |title, count| {
            title.child(
                div().font_weight(FontWeight::NORMAL).text_size(px(12.)).text_color(t.text_secondary).child(format!("Live · {count}")),
            )
        })
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for TeamPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root = v_flex().id("dove-team").track_focus(&self.focus_handle).size_full();
        let Some(service) = self.service.clone() else {
            return root.child(self.render_off(None, &t));
        };
        let service = service.read(cx);
        let body: AnyElement = match service.state() {
            State::Off => self.render_off(None, &t),
            State::Ended(reason) => self.render_off(Some(reason.clone()), &t),
            State::Starting { role, .. } => self.render_starting(*role, &t),
            State::On(live) => {
                let mates = live.mates();
                v_flex()
                    .id("team-sections")
                    .size_full()
                    .gap(px(14.))
                    .p(px(10.))
                    .child(self.render_session(live, &t))
                    .child(self.render_people(live, &mates, &t))
                    .when(live.admitted, |body| {
                        body.child(self.render_conflicts(&live.conflicts, &t)).child(self.render_health(live, &mates, &t))
                    })
                    .overflow_y_scrollbar()
                    .into_any_element()
            }
        };
        root.child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use std::prelude::rust_2024::test;

    #[test]
    fn line_ranges_read_as_people_count_them() {
        assert_eq!(lines(&(39..52)), "lines 40–52");
        assert_eq!(lines(&(6..7)), "line 7");
        assert_eq!(lines(&(11..11)), "before line 12");
    }

    #[test]
    fn excerpts_keep_the_first_lines() {
        assert_eq!(excerpt("a\nb"), "a\nb");
        assert_eq!(excerpt("1\n2\n3\n4\n5\n6"), "1\n2\n3\n4\n…");
        assert_eq!(excerpt(""), "(nothing)");
    }

    #[test]
    fn checked_ago_buckets_match_rendered_text() {
        assert_eq!(format_ago(Duration::from_secs(0)), "0 s ago");
        assert_eq!(format_ago(Duration::from_secs(1)), "1 s ago");
        assert_eq!(format_ago(Duration::from_secs(59)), "59 s ago");
        assert_eq!(format_ago(Duration::from_secs(60)), "1 min ago");
        assert_eq!(format_ago(Duration::from_secs(119)), "1 min ago");
        assert_eq!(format_ago(Duration::from_secs(120)), "2 min ago");

        assert_ne!(ago_bucket(Duration::from_secs(0)), ago_bucket(Duration::from_secs(1)));
        assert_ne!(ago_bucket(Duration::from_secs(59)), ago_bucket(Duration::from_secs(60)));
        assert_eq!(ago_bucket(Duration::from_secs(60)), ago_bucket(Duration::from_secs(119)));
        assert_ne!(ago_bucket(Duration::from_secs(119)), ago_bucket(Duration::from_secs(120)));
    }
}
