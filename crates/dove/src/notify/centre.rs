//! The bell's popover (frame 167831, and the sheet 169739's Pausing,
//! Muting one kind and All caught up): All | Needs you, Mark all read and
//! the gear's menu (pause, clear, settings); what needs you first, then
//! today, yesterday and earlier; each notification with its unread dot,
//! its kind's tile, what it is about and how long ago, and its buttons. A
//! hovered one shows ⋯: mark it read, mute its task or flow, mute
//! everything like it. While paused, a strip says until when.

use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Day, Entry, Kind, Pause};
use crate::{
    kit::{Btn, Control as _, Menu, MenuEvent, MenuItem, menu_overlay},
    shell::popups::ShellPopups,
    theme::{Tokens, tokens, with_alpha},
};

/// The popover's width and its tallest.
pub const WIDTH: f32 = 400.;
const MAX_HEIGHT: f32 = 720.;

/// What the popover keeps between frames.
#[derive(Default)]
struct Ui {
    /// "Needs you" is picked.
    needs_only: bool,
    menu: Option<(Entity<Menu>, Subscription)>,
    scroll: ScrollHandle,
}

impl Global for Ui {}

/// Whether one of the popover's menus is open (a click in it isn't a
/// click outside the popover).
pub fn menu_open(cx: &App) -> bool {
    cx.try_global::<Ui>().is_some_and(|ui| ui.menu.is_some())
}

/// Close a menu the popover opened (the popover closed).
pub fn closed(cx: &mut App) {
    cx.default_global::<Ui>().menu = None;
}

fn open_menu(items: Vec<MenuItem>, position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    // Closed, the menu gives the focus back to the popover (so Esc closes
    // it), unless what its item did took the focus elsewhere. Read before
    // the menu exists: it takes the focus as it opens.
    let before = window.focused(cx);
    let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopRight, window, cx).width(270.));
    let focus = menu.read(cx).focus_handle(cx);
    let handle = window.window_handle();
    let menu_focus = focus.clone();
    let subscription = cx.subscribe(&menu, move |_, event: &MenuEvent, cx| {
        if matches!(event, MenuEvent::Dismissed) {
            closed(cx);
            let (before, menu_focus) = (before.clone(), menu_focus.clone());
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let Some(before) = before else { return };
                    if window.focused(cx).is_none_or(|focused| focused == menu_focus) {
                        before.focus(window, cx);
                    }
                });
            });
            cx.refresh_windows();
        }
    });
    window.defer(cx, move |window, cx| focus.focus(window, cx));
    cx.default_global::<Ui>().menu = Some((menu, subscription));
    cx.refresh_windows();
}

/// Settings › Notifications.
pub fn open_settings(window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_settings_page(crate::settings::registry::Page::Notifications, window, cx));
    });
}

fn close_popover(popups: &WeakEntity<ShellPopups>, window: &mut Window, cx: &mut App) {
    let _ = popups.update(cx, |popups, cx| popups.close(window, cx));
}

/// The popover.
pub fn render(popups: WeakEntity<ShellPopups>, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let now = Local::now();
    cx.default_global::<Ui>();
    let needs_only = cx.global::<Ui>().needs_only;
    let entries: Vec<Entry> = cx
        .try_global::<super::Centre>()
        .map(|centre| centre.entries.iter().filter(|entry| super::listed(entry)).cloned().collect())
        .unwrap_or_default();
    let needs = entries.iter().filter(|entry| entry.needs_you()).count();
    let paused = super::paused_until(now);
    let menu = cx.global::<Ui>().menu.as_ref().map(|(menu, _)| menu.clone());

    let gear = {
        div()
            .id("notify-gear")
            .control(accesskit::Role::Button, "Notification options", &t)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(22.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .on_click(move |event, window, cx| {
                let paused = super::paused_until(Local::now()).is_some();
                let mut items = Vec::new();
                if paused {
                    items.push(MenuItem::new("Resume notifications").icon(IconName::Bell).on_select(|_, cx| super::resume(cx)));
                } else {
                    items.extend([
                        MenuItem::new("Pause for 1 hour").icon(IconName::BellOff).on_select(|_, cx| super::pause(Pause::HourFromNow, cx)),
                        MenuItem::new("Pause until tomorrow").detail("08:00").on_select(|_, cx| super::pause(Pause::UntilMorning, cx)),
                        MenuItem::new("Pause until I resume").on_select(|_, cx| super::pause(Pause::UntilResumed, cx)),
                    ]);
                }
                items.extend([
                    MenuItem::separator(),
                    MenuItem::new("Clear all").icon(IconName::Trash).on_select(|_, cx| super::clear(cx)),
                    MenuItem::separator(),
                    MenuItem::new("Notification settings").icon(IconName::Settings).on_select(open_settings),
                ]);
                open_menu(items, event.position(), window, cx);
            })
            .child(Icon::new(IconName::Settings).size(px(16.)).text_color(t.text_secondary))
    };

    let head = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .w_full()
        .h(px(if paused.is_some() || entries.is_empty() { 44. } else { 46. }))
        .pl(px(14.))
        .pr(px(if paused.is_some() { 12. } else { 10. }))
        .border_b_1()
        .border_color(t.border_subtle)
        .child(
            div()
                .text_size(px(if paused.is_some() || entries.is_empty() { 13. } else { 13.5 }))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child("Notifications"),
        )
        .when(paused.is_none() && !entries.is_empty(), |this| this.child(segment(needs_only, needs, &t)))
        .child(div().flex_1())
        .map(|this| match paused {
            Some(_) => this.child(
                div()
                    .id("notify-resume")
                    .control(accesskit::Role::Button, "Resume notifications", &t)
                    .text_size(px(12.))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .on_click(|_, _, cx| super::resume(cx))
                    .child("Resume"),
            ),
            None if !entries.is_empty() => this
                .child(
                    div()
                        .id("notify-mark-all")
                        .control(accesskit::Role::Button, "Mark all read", &t)
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .on_click(|_, _, cx| super::mark_all_read(cx))
                        .child("Mark all read"),
                )
                .child(gear),
            None => this.child(gear),
        });

    let strip =
        paused.map(|until| {
            let until = if until >= super::FOREVER_MS { "you resume".to_string() } else { super::clock(until) };
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .w_full()
                .py(px(10.))
                .px(px(14.))
                .bg(with_alpha(t.yellow, 0x0f))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(Icon::new(IconName::Clock).size(px(15.)).text_color(t.yellow))
                .child(
                    div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(format!(
                        "Paused until {until}. They still collect here, but {} won't show any.",
                        dove_os::notify::SYSTEM_NAME
                    )),
                )
        });

    if entries.is_empty() {
        let working: usize = crate::tasks::tasks(cx).iter().map(|task| task.working_agents()).sum();
        let line = match working {
            0 => "Nothing is running. You'll hear when something needs you.".to_string(),
            1 => "1 agent is working. You'll hear when it needs you.".to_string(),
            n => format!("{n} agents are working. You'll hear when they need you."),
        };
        return card(&t)
            .h(px(280.))
            .child(head)
            .children(strip)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(40.))
                            .rounded(px(12.))
                            .bg(t.surface_subtle)
                            .child(Icon::new(IconName::Bell).size(px(16.)).text_color(t.text_muted)),
                    )
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("You're all caught up"))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(line)),
            )
            .when_some(menu, |this, menu| this.child(menu_overlay(&menu, cx)))
            .into_any_element();
    }

    // Needs you, then by day.
    let mut rows: Vec<AnyElement> = Vec::new();
    let waiting: Vec<&Entry> = entries.iter().filter(|entry| entry.needs_you()).collect();
    if !waiting.is_empty() {
        rows.push(section("NEEDS YOU", &t).into_any_element());
        rows.extend(waiting.iter().map(|entry| row(entry, &popups, now, &t, window, cx)));
    }
    if !needs_only {
        let mut day: Option<Day> = None;
        for entry in entries.iter().filter(|entry| !entry.needs_you()) {
            let this_day = super::day_of(entry.at, now);
            if day != Some(this_day) {
                rows.push(section(this_day.label(), &t).into_any_element());
                day = Some(this_day);
            }
            rows.push(row(entry, &popups, now, &t, window, cx));
        }
    }
    let scroll = cx.global::<Ui>().scroll.clone();
    let foot_popups = popups.clone();
    card(&t)
        .max_h(px(MAX_HEIGHT))
        .child(head)
        .children(strip)
        .child(div().id("notify-list").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().track_scroll(&scroll).children(rows))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .w_full()
                .py(px(10.))
                .px(px(14.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(Icon::new(IconName::Bell).size(px(16.)).text_color(t.text_muted))
                .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(footnote()))
                .child(
                    div()
                        .id("notify-settings")
                        .control(accesskit::Role::Link, "Notification settings", &t)
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .on_click(move |_, window, cx| {
                            close_popover(&foot_popups, window, cx);
                            open_settings(window, cx);
                        })
                        .child("Settings"),
                ),
        )
        .when_some(menu, |this, menu| this.child(menu_overlay(&menu, cx)))
        .into_any_element()
}

/// The foot's line: where else notifications show.
fn footnote() -> String {
    let only_away: bool = crate::settings::store::get(super::ids::ONLY_AWAY, None);
    let windows = Kind::ALL.iter().any(|kind| kind.channels().windows);
    match (windows, only_away) {
        (false, _) => format!("{} are off", dove_os::notify::NOTIFICATIONS_TITLE),
        (true, true) => format!("Also shown by {} when you're in another app", dove_os::notify::SYSTEM_NAME),
        (true, false) => format!("Also shown by {}", dove_os::notify::SYSTEM_NAME),
    }
}

fn card(t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .w(px(WIDTH))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(12.))
        .shadow(vec![t.drop_shadow(18., 44., 0xb0)])
        .overflow_hidden()
}

/// All | Needs you N.
fn segment(needs_only: bool, needs: usize, t: &Tokens) -> impl IntoElement {
    let option = |id: &'static str, label: String, on: bool, pick: bool| {
        div()
            .id(id)
            .control(accesskit::Role::Tab, label.clone(), t)
            .aria_selected(on)
            .py(px(3.))
            .px(px(10.))
            .rounded(px(5.))
            .text_size(px(12.))
            .line_height(px(15.))
            .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
            .when(!on, |this| this.text_color(t.text_secondary).cursor_pointer().hover(|this| this.bg(t.surface_hover)))
            .on_click(move |_, _, cx| {
                cx.default_global::<Ui>().needs_only = pick;
                cx.refresh_windows();
            })
            .child(label)
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(7.))
        .bg(t.surface_subtle)
        .child(option("notify-all", "All".into(), !needs_only, false))
        .child(option("notify-needs", if needs > 0 { format!("Needs you {needs}") } else { "Needs you".into() }, needs_only, true))
}

fn section(label: &'static str, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .w_full()
        .pt(px(10.))
        .pb(px(4.))
        .px(px(14.))
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text_muted)
        .child(label)
}

/// One notification.
fn row(
    entry: &Entry,
    popups: &WeakEntity<ShellPopups>,
    now: chrono::DateTime<Local>,
    t: &Tokens,
    _: &mut Window,
    _: &mut App,
) -> AnyElement {
    let id = entry.id;
    let notice = &entry.notice;
    let kind = notice.kind;
    let (icon, hue) = (kind.icon(), kind.hue(t));
    let actions: Vec<AnyElement> = notice
        .actions
        .iter()
        .enumerate()
        .map(|(ix, action)| {
            let popups = popups.clone();
            let button =
                Btn::new(SharedString::from(format!("notify-act-{id}-{ix}")), action.label.clone()).on_click(move |_, window, cx| {
                    // What needs you is answered in place (Allow, Deny, a
                    // pause's Continue); the rest, Open among them, open something.
                    let stays = kind == Kind::NeedsYou && entry_label(id, ix, cx).is_some_and(|label| label != "Open");
                    if !stays {
                        close_popover(&popups, window, cx);
                    }
                    super::act(id, ix, window, cx);
                });
            if action.primary { button.primary().into_any_element() } else { button.into_any_element() }
        })
        .collect();
    let open_popups = popups.clone();
    let hovered = SharedString::from(format!("notify-row-{id}"));
    let source = notice.source.clone();
    div()
        .id(hovered.clone())
        .control(accesskit::Role::ListItem, if entry.read { notice.title.to_string() } else { format!("Unread: {}", notice.title) }, t)
        .group(hovered.clone())
        .relative()
        .flex()
        .flex_none()
        .gap(px(10.))
        .w_full()
        .pt(px(10.))
        .pb(px(10.))
        .pl(px(12.))
        .pr(px(14.))
        .border_b_1()
        .border_color(t.border_subtle)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .on_click(move |_, window, cx| {
            close_popover(&open_popups, window, cx);
            super::open(id, window, cx);
        })
        .child(div().flex_none().mt(px(0.)).size(px(6.)).rounded(px(3.)).when(!entry.read, |this| this.bg(t.blue)))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(px(7.))
                .bg(with_alpha(hue, 0x29))
                .child(Icon::new(icon).size(px(kind.icon_size())).text_color(hue)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(17.))
                        .when(!entry.read, |this| this.font_weight(FontWeight::MEDIUM))
                        .text_color(t.text)
                        .child(notice.title.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .when(!notice.detail.is_empty(), |this| {
                            this.child(div().min_w_0().truncate().text_color(t.text_muted).child(notice.detail.clone()))
                        })
                        .child(div().flex_none().text_color(t.text_faint).child(format!("· {}", super::ago(entry.at, now)))),
                )
                .when(!actions.is_empty(), |this| this.child(div().flex().items_center().gap(px(6.)).pt(px(3.)).children(actions))),
        )
        .child(
            div()
                .id(SharedString::from(format!("notify-more-{id}")))
                .control(accesskit::Role::Button, "More", t)
                .absolute()
                .top(px(14.5))
                .right(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(px(5.))
                .bg(t.surface_active)
                .invisible()
                .group_hover(hovered, |this| this.visible())
                .cursor_pointer()
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    let mut items = vec![
                        MenuItem::new("Mark as read").icon(IconName::Check).on_select(move |_, cx| super::mark_read(id, cx)),
                        MenuItem::separator(),
                    ];
                    if let Some((key, name)) = source.clone() {
                        let what = match kind {
                            Kind::Scheduled | Kind::SharedFlow => "this flow only",
                            Kind::PullRequest => "this pull request only",
                            _ => "this task only",
                        };
                        items.push(
                            MenuItem::new(format!("Mute {name}"))
                                .icon(IconName::BellOff)
                                .detail(what)
                                .on_select(move |_, cx| super::mute_source(key.clone(), name.clone(), cx)),
                        );
                    }
                    if kind != Kind::NeedsYou {
                        items.push(MenuItem::new(kind.every()).icon(kind.icon()).on_select(move |_, cx| super::mute_kind(kind, cx)));
                    }
                    items.extend([
                        MenuItem::separator(),
                        MenuItem::new("Notification settings").icon(IconName::Settings).on_select(open_settings),
                    ]);
                    open_menu(items, event.position(), window, cx);
                })
                .child(Icon::new(IconName::Ellipsis).size(px(14.)).text_color(t.text_secondary)),
        )
        .into_any_element()
}

fn entry_label(id: u64, ix: usize, cx: &App) -> Option<SharedString> {
    super::entry(id, cx)?.notice.actions.get(ix).map(|action| action.label.clone())
}
