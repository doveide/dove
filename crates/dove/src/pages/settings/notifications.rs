//! Settings › Notifications (frame 168760): on the left, "Tell me when"
//! with each kind's In Dove, Windows and Sound (an agent that needs you
//! always shows in Dove: its box is locked); on the right, how Windows
//! notifications look, pausing and quiet hours, and what happens when the
//! window is closed. The behaviour is [`crate::notify`]'s.

use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use crate::kit;
use crate::{
    kit::Control as _,
    notify::{self, Kind, Pause, ids},
    settings::{
        registry::{Choice, Control, Def, Page, PageDef, Setting},
        store::{self, RowCx, Scope},
    },
    theme::tokens,
};

pub const PAGE: PageDef = PageDef {
    id: Page::Notifications,
    title: "Notifications",
    subtitle: "What Dove tells you about, and where. Anything that needs you always shows in Dove, in the bell and on the Agents tab.",
    icon: IconName::Bell,
    settings: SETTINGS,
};

/// Rows the page doesn't draw: values the table and the bell keep.
fn never_shown(_: &App) -> bool {
    false
}

/// The OS can't show Dove's notifications here ([`notify::toast::available`]),
/// other than by having them turned off ([`system_turned_off`]).
fn system_unavailable(_: &App) -> bool {
    !notify::toast::available() && !notify::toast::turned_off()
}

/// The OS has Dove's notifications turned off ([`notify::toast::turned_off`]).
fn system_turned_off(_: &App) -> bool {
    notify::toast::turned_off()
}

/// Where macOS turns an app's notifications on.
const NOTIFICATION_SETTINGS: &str = "x-apple.systempreferences:com.apple.Notifications-Settings.extension";

/// The link to the OS's notification settings.
fn open_system_settings(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    kit::link("notify-open-system-settings", "Open System Settings", 12.5, &t, |_, cx| cx.open_url(NOTIFICATION_SETTINGS))
        .into_any_element()
}

/// Why, and where they go instead.
const SYSTEM_UNAVAILABLE: &str = if cfg!(target_os = "macos") {
    "macOS shows Dove's notifications only when Dove runs from its app bundle. Until then they show in Dove's corner and the bell."
} else {
    "No notification service answers on this desktop, so Dove's notifications show in its corner and the bell."
};

/// This desktop has a tray (or Dock) for Dove to stay in.
fn tray_offered(_: &App) -> bool {
    dove_os::tray::supported()
}

/// The taskbar (or Dock) can carry a count here.
fn badge_offered(_: &App) -> bool {
    dove_os::badge::supported()
}

const SYSTEM: &str = dove_os::notify::NOTIFICATIONS_TITLE;
const QUIET: &str = "Quiet";
const CLOSED: &str = "When the window is closed";

/// Pause notifications' choices; the value kept is when the pause ends
/// ([`ids::PAUSED_UNTIL`]).
const PAUSE_CHOICES: &[Choice] = &[
    Choice::new(Def::Str("off"), "Off"),
    Choice::new(Def::Str("hour"), "For 1 hour"),
    Choice::new(Def::Str("morning"), "Until tomorrow").desc("Until 08:00."),
    Choice::new(Def::Str("resume"), "Until I resume"),
];

/// A hidden channel setting of one kind.
const fn channel(id: &'static str, on: bool) -> Setting {
    Setting::new(id, Page::Notifications, "", "", Def::Bool(on), Control::Note("")).when(never_shown)
}

pub const SETTINGS: &[Setting] = &[
    Setting::new("notify.table", Page::Notifications, "", "Tell me when", Def::Null, Control::Block(table))
        .words("notify notification alert sound windows toast agent needs ready review fails flow schedule pull request spending shared"),
    channel("notify.needs_you.windows", true),
    channel("notify.needs_you.sound", true),
    channel("notify.ready.dove", true),
    channel("notify.ready.windows", true),
    channel("notify.ready.sound", false),
    channel("notify.failed.dove", true),
    channel("notify.failed.windows", true),
    channel("notify.failed.sound", false),
    channel("notify.scheduled.dove", true),
    channel("notify.scheduled.windows", false),
    channel("notify.pull_request.dove", true),
    channel("notify.pull_request.windows", true),
    channel("notify.pull_request.sound", false),
    channel("notify.spending.dove", true),
    channel("notify.spending.windows", true),
    channel("notify.spending.sound", false),
    channel("notify.shared_flow.dove", true),
    channel("notify.shared_flow.windows", false),
    Setting::new(ids::ONLY_AWAY, Page::Notifications, SYSTEM, "Only when I'm in another app", Def::Bool(true), Control::Toggle)
        .words("toast focus front banner"),
    Setting::new(ids::DETAILS, Page::Notifications, SYSTEM, "Show the details", Def::Bool(true), Control::Toggle)
        .desc("The command or question, not just \u{201c}an agent needs you\u{201d}")
        .words("privacy toast text"),
    Setting::new(ids::BUTTONS, Page::Notifications, SYSTEM, "Buttons on them", Def::Bool(true), Control::Toggle)
        .desc("Allow once, Open")
        .words("toast actions allow"),
    Setting::new(
        "notify.system.off",
        Page::Notifications,
        SYSTEM,
        "Turned off in System Settings",
        Def::Null,
        Control::Custom(open_system_settings),
    )
    .desc("macOS has Dove's notifications turned off, so they show in Dove's corner and the bell.")
    .words("denied permission allow system settings")
    .when(system_turned_off),
    Setting::new("notify.windows.unavailable", Page::Notifications, SYSTEM, "", Def::Null, Control::Note(SYSTEM_UNAVAILABLE))
        .when(system_unavailable),
    Setting::new(ids::PAUSE, Page::Notifications, QUIET, "Pause notifications", Def::Null, Control::Custom(pause_select))
        .words("pause mute snooze do not disturb"),
    Setting::new(ids::QUIET, Page::Notifications, QUIET, "Quiet hours", Def::Bool(false), Control::Toggle)
        .desc("22:00 to 08:00")
        .words("night do not disturb sleep"),
    Setting::new(
        "notify.quiet.note",
        Page::Notifications,
        QUIET,
        "",
        Def::Null,
        Control::Note("While quiet, agents that need you simply wait."),
    ),
    Setting::new("notify.muted.list", Page::Notifications, QUIET, "Muted", Def::Null, Control::Custom(muted_list))
        .desc("Each one's notifications are dropped until you unmute it")
        .words("mute unmute muted task flow pull request source")
        .when(any_muted),
    Setting::new(ids::TRAY, Page::Notifications, CLOSED, "Keep agents working", Def::Bool(true), Control::Toggle)
        .desc(if dove_os::tray::lives_in_dock() { "Dove stays in the Dock, its menu in the menu bar" } else { "Dove stays in the tray" })
        .words("tray dock menu bar background close quit")
        .when(tray_offered),
    Setting::new(
        ids::TASKBAR_COUNT,
        Page::Notifications,
        CLOSED,
        if dove_os::tray::lives_in_dock() { "Count on the Dock icon" } else { "Count on the taskbar icon" },
        Def::Bool(true),
        Control::Toggle,
    )
    .desc("How many things need you")
    .words("badge taskbar dock count overlay")
    .when(badge_offered)
    .on_change(notify::tray::update),
    Setting::new(ids::PAUSED_UNTIL, Page::Notifications, QUIET, "", Def::Int(0), Control::Note("")).when(never_shown),
    Setting::new(ids::MUTED, Page::Notifications, QUIET, "", Def::Strs(&[]), Control::Note("")).when(never_shown),
    Setting::new(ids::MUTED_NAMES, Page::Notifications, QUIET, "", Def::Null, Control::Note("")).when(never_shown),
    Setting::new(ids::CARRIED, Page::Notifications, QUIET, "", Def::Bool(false), Control::Note("")).when(never_shown),
];

/// "Pause notifications": Off, or until when.
fn pause_select(row: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let now = Local::now();
    let current = match notify::paused_until(now) {
        None => "off",
        Some(until) if until >= notify::pause_end(Pause::UntilResumed, now) => "resume",
        Some(until) if until > notify::pause_end(Pause::HourFromNow, now) => "morning",
        Some(_) => "hour",
    };
    let _ = row;
    kit::select(
        "notify-pause",
        PAUSE_CHOICES,
        &json!(current),
        None,
        &t,
        cx,
        std::rc::Rc::new(|value: serde_json::Value, _, _: &mut Window, cx: &mut App| match value.as_str() {
            Some("hour") => notify::pause(Pause::HourFromNow, cx),
            Some("morning") => notify::pause(Pause::UntilMorning, cx),
            Some("resume") => notify::pause(Pause::UntilResumed, cx),
            _ => notify::resume(cx),
        }),
    )
}

/// Some source is muted ("Mute <task>" in the bell).
fn any_muted(_: &App) -> bool {
    !store::get::<Vec<String>>(ids::MUTED, None).is_empty()
}

/// "Muted": each muted source with Unmute.
fn muted_list(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let muted: Vec<String> = store::get(ids::MUTED, None);
    let names: serde_json::Map<String, serde_json::Value> = store::get(ids::MUTED_NAMES, None);
    div()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(6.))
        .children(muted.into_iter().enumerate().map(|(ix, key)| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .line_height(px(15.))
                        .text_color(t.text)
                        .child(notify::muted_name(&key, &names)),
                )
                .child(kit::link(("notify-unmute", ix), "Unmute", 12.5, &t, move |_, cx| notify::unmute_source(&key, cx)))
        }))
        .into_any_element()
}

/// The three columns' width.
const COLUMN: f32 = 70.;

/// "Tell me when": a row per kind, its In Dove, Windows and Sound.
fn table(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let head = |label: &'static str| {
        div()
            .flex()
            .flex_none()
            .justify_center()
            .w(px(COLUMN))
            .text_size(px(11.5))
            .line_height(px(14.))
            .text_color(t.text_muted)
            .child(label)
    };
    let rows: Vec<AnyElement> = Kind::ALL
        .iter()
        .map(|kind| {
            let kind = *kind;
            let channels = kind.channels();
            let (label, example) = kind.label();
            let cell = |channel: &'static str, on: bool, shown: bool| {
                let locked = kind == Kind::NeedsYou && channel == "dove";
                let body = if !shown {
                    div().text_size(px(12.)).text_color(t.text_faint).child("\u{2013}").into_any_element()
                } else {
                    let name = match channel {
                        "dove" => format!("{label}: in Dove"),
                        "windows" => format!("{label}: from {}", dove_os::notify::SYSTEM_NAME),
                        _ => format!("{label}: with a sound"),
                    };
                    let id = SharedString::from(format!("notify-{}-{channel}", kind.id()));
                    // A locked box is no Tab stop: there's nothing to change.
                    let checkbox = if locked {
                        div().id(id).role(accesskit::Role::CheckBox).aria_label(name)
                    } else {
                        div().id(id).control(accesskit::Role::CheckBox, name, &t)
                    };
                    // The cell centres the 14 px checkbox alone, as in every
                    // other row; the lock hangs off its right side.
                    checkbox
                        .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
                        .aria_disabled(locked)
                        .relative()
                        .flex()
                        .items_center()
                        .when(!locked, |this| {
                            this.cursor_pointer().on_click(move |_, _, cx| {
                                store::set(&kind.setting(channel), &Scope::User, Some(json!(!on)), cx);
                            })
                        })
                        .child(kit::checkbox(on, &t))
                        .when(locked, |this| {
                            this.child(
                                div()
                                    .id("notify-lock")
                                    .absolute()
                                    .left(px(17.))
                                    .top(px(-0.5))
                                    .tooltip(|window, cx| Tooltip::new("Always shown in Dove").build(window, cx))
                                    .child(Icon::new(IconName::Lock).size(px(15.)).text_color(t.text_faint)),
                            )
                        })
                        .into_any_element()
                };
                div().flex().flex_none().justify_center().items_center().w(px(COLUMN)).child(body)
            };
            let (icon, hue, size) = (kind.icon(), kind.hue(&t), kind.icon_size());
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .min_h(px(48.))
                .py(px(6.))
                .pl(px(14.))
                .pr(px(8.))
                .child(div().flex().flex_none().justify_center().w(px(15.)).child(Icon::new(icon).size(px(size)).text_color(hue)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(label))
                        .when_some(example, |this, example| {
                            this.child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(example))
                        }),
                )
                .child(cell("dove", channels.dove, true))
                .child(cell("windows", channels.windows, true))
                .child(cell("sound", channels.sound, kind.has_sound()))
                .into_any_element()
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .pl(px(15.))
                .pr(px(9.))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.5))
                        .line_height(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_secondary)
                        .child("Tell me when"),
                )
                .child(head("In Dove"))
                .child(head(dove_os::notify::SYSTEM_TITLE))
                .child(head("Sound")),
        )
        .child(kit::card(rows, &t))
        .into_any_element()
}
