//! When the window is closed (Settings › Notifications › When the window
//! is closed; sheet 169739 "Window closed, agents still working"): with
//! agents still at work, Dove stays in the tray instead of quitting; the
//! tray's menu (the sheet's dark card on Windows, the OS's own menu on
//! macOS and Linux) says what is going on and opens Dove, pauses the agents
//! or the notifications, or quits. And the taskbar (or Dock) icon carries a
//! count of what needs you. The OS side is [`dove_os::tray`] and
//! [`dove_os::badge`].

use std::rc::Rc;

use dove_os::tray::{Event, Menu, Tray as OsTray};
use raw_window_handle::HasWindowHandle;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::ids;
use crate::{
    agents::{AgentStore, is_running},
    kit::Control as _,
    settings::store,
    tasks::{self, Column},
    theme::tokens,
};

/// What the tray asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrayCommand {
    Open,
    /// Right click on Windows: the card, at the cursor (screen pixels,
    /// `scale` pixels per point).
    Menu {
        x: i32,
        y: i32,
        scale: f32,
    },
    PauseAgents,
    PauseNotifications,
    Quit,
}

/// The tray's (menu bar's) icon on macOS and Linux: the app icon as it is at
/// that size, with the one-colour mark. Windows shows the exe's own icon,
/// whose 16 px image is the same.
const ICON: &[u8] = include_bytes!("../../../../assets/brand/tray-icon.png");

/// The menu's items, in order, where the OS draws the menu (macOS, Linux);
/// Windows' card has the same.
const ITEMS: [(&str, TrayCommand); 4] = [
    ("Open Dove", TrayCommand::Open),
    ("Pause all agents", TrayCommand::PauseAgents),
    ("Pause notifications", TrayCommand::PauseNotifications),
    ("Quit Dove", TrayCommand::Quit),
];

/// Opens a window again once none is left (main's `reopen`).
type Reopen = Rc<dyn Fn(&mut App)>;

#[derive(Default)]
struct Tray {
    reopen: Option<Reopen>,
    /// Shown: the window was closed while agents worked.
    shown: bool,
    /// The icon in the tray, while shown.
    icon: Option<OsTray>,
    /// Where the tray's clicks go.
    commands: Option<smol::channel::Sender<TrayCommand>>,
    /// The last count put on the taskbar icon.
    count: Option<usize>,
    /// The menu's window, while it is open.
    menu: Option<AnyWindowHandle>,
    /// The window's close asked what agents do and the answer was to keep
    /// them working (or paused) in the tray: the next close keeps Dove
    /// running whatever Settings says.
    keep_once: bool,
    /// The user chose Pause on close or from the tray menu, so Dove stays in
    /// the tray until a window reopens or the user quits (even though the
    /// paused agents are no longer actively working).
    keep_paused: bool,
}

impl Global for Tray {}

pub fn init(cx: &mut App) {
    let (sender, receiver) = smol::channel::unbounded::<TrayCommand>();
    cx.default_global::<Tray>().commands = Some(sender);
    cx.spawn(async move |cx| {
        while let Ok(command) = receiver.recv().await {
            cx.update(|cx| run(command, cx));
        }
    })
    .detach();
}

/// How to open a window again (from main, which knows the projects).
pub fn set_reopen(reopen: impl Fn(&mut App) + 'static, cx: &mut App) {
    cx.default_global::<Tray>().reopen = Some(Rc::new(reopen));
}

/// Open a window again, from the tray. The window takes Dove out of the
/// tray ([`hide`]); one that can't open leaves the icon where it is.
pub fn reopen(cx: &mut App) {
    let reopen = cx.try_global::<Tray>().and_then(|tray| tray.reopen.clone());
    if let Some(reopen) = reopen {
        reopen(cx);
    }
}

/// Whether this instance may stay in the tray: the main instance, or a
/// test instance (`DOVE_AUTOMATION=1`) started with
/// `DOVE_AUTOMATION_TRAY=1`, so the tray can be tried on a scratch
/// profile without touching the user's dove.
pub fn may_keep_running(main_instance: bool) -> bool {
    let on = |name: &str| std::env::var_os(name).is_some_and(|value| value == "1");
    main_instance || (on("DOVE_AUTOMATION") && on("DOVE_AUTOMATION_TRAY"))
}

/// Whether closing the last window can leave Dove in the tray here.
pub fn possible(main_instance: bool) -> bool {
    may_keep_running(main_instance) && dove_os::tray::supported()
}

/// Whether an agent session is actively working or waiting on the user for an
/// answer. Idle `Status::Interrupted` sessions (left over from an earlier
/// close) do not count as active work.
pub(crate) fn session_active(status: &dove_agents::Status, needs_you: bool, subagents: &[dove_agents::Subagent]) -> bool {
    needs_you || is_running(status) || subagents.iter().any(|agent| is_running(&agent.status))
}

/// Whether any agent session is actively working or waiting on the user.
pub fn has_active_agents(cx: &App) -> bool {
    AgentStore::try_read_global(cx).is_some_and(|store| {
        store.sessions().iter().any(|session| {
            let session = session.read(cx);
            session_active(session.status(), session.needs_you(), session.subagents())
        })
    })
}

/// Whether any agent session working inside `root` is active or waiting on the
/// user.
pub fn has_active_agents_in(root: &std::path::Path, cx: &App) -> bool {
    AgentStore::try_read_global(cx).is_some_and(|store| {
        store.sessions().iter().any(|session| {
            let session = session.read(cx);
            let cwd = session.cwd();
            (dove_os::paths::same_path(cwd, root) || dove_os::paths::within(root, cwd) || dove_os::paths::within(cwd, root))
                && session_active(session.status(), session.needs_you(), session.subagents())
        })
    })
}

/// The window is closing and its agents are to go on (or wait, paused) in
/// the tray: the coming close keeps Dove running even when Settings ›
/// Notifications doesn't.
pub fn keep_on_close(paused: bool, cx: &mut App) {
    let tray = cx.default_global::<Tray>();
    tray.keep_once = true;
    tray.keep_paused = paused;
}

/// Whether the last window closing should keep Dove running in the tray.
fn should_keep_in_tray(tray_supported: bool, asked: bool, active_agents: bool, setting_enabled: bool) -> bool {
    tray_supported && (asked || (active_agents && setting_enabled))
}

/// What Dove should do once it is in the tray with no windows open and agent
/// status settles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayIdleAction {
    Stay,
    ShutdownIdleLsp,
    HideAndShutdownIdleLsp,
    Quit,
}

fn idle_action_in_tray(
    shown: bool,
    windows_empty: bool,
    active_agents: bool,
    keep_paused: bool,
    pending_toasts: bool,
    lives_in_dock: bool,
) -> TrayIdleAction {
    if !shown || !windows_empty || active_agents {
        return TrayIdleAction::Stay;
    }
    if keep_paused {
        return TrayIdleAction::ShutdownIdleLsp;
    }
    if pending_toasts {
        return TrayIdleAction::Stay;
    }
    if lives_in_dock { TrayIdleAction::HideAndShutdownIdleLsp } else { TrayIdleAction::Quit }
}

/// The last window closed: keep running in the tray when agents are at
/// work and Settings says so (or the close asked and was told to keep
/// them). `false`: quit as usual. Once in the tray, Dove stays there (the
/// tray's menu closing is a window closing too) until all active agents
/// finish, a window reopens, or it is quit.
pub fn keep_running(cx: &mut App) -> bool {
    let (shown, asked, keep_paused) =
        cx.try_global::<Tray>().map_or((false, false, false), |tray| (tray.shown, tray.keep_once, tray.keep_paused));
    let active = has_active_agents(cx);
    if shown {
        if active || keep_paused || super::has_pending_toasts(cx) {
            return true;
        }
        hide(cx);
        return false;
    }
    if !should_keep_in_tray(dove_os::tray::supported(), asked, active, store::get::<bool>(ids::TRAY, None)) {
        return false;
    }
    cx.default_global::<Tray>().shown = true;
    // Without an icon nothing would show that Dove still runs: quit as usual.
    if !show(cx) {
        hide(cx);
        return false;
    }
    true
}

/// Called after agent state or pending toast flushes settle: when Dove stayed
/// in the tray for working agents and none remain active, release idle LSPs
/// (macOS) or quit cleanly (Windows / Linux).
pub(super) fn check_idle(cx: &mut App) {
    let (shown, keep_paused) = cx.try_global::<Tray>().map_or((false, false), |tray| (tray.shown, tray.keep_paused));
    let action = idle_action_in_tray(
        shown,
        cx.windows().is_empty(),
        has_active_agents(cx),
        keep_paused,
        super::has_pending_toasts(cx),
        dove_os::tray::lives_in_dock(),
    );
    match action {
        TrayIdleAction::Stay => {}
        TrayIdleAction::ShutdownIdleLsp => crate::lsp::shutdown_idle(cx),
        TrayIdleAction::HideAndShutdownIdleLsp => {
            hide(cx);
            crate::lsp::shutdown_idle(cx);
        }
        TrayIdleAction::Quit => {
            hide(cx);
            cx.quit();
        }
    }
}

/// Put Dove in the tray, or bring its words up to date. An icon that can't
/// be updated (the tray's host went away) is made again. `false` when
/// there is no icon.
fn show(cx: &mut App) -> bool {
    let lines = summary(cx);
    let tooltip = format!("Dove · {}", lines.join(" · "));
    let menu = Menu { lines, items: ITEMS.iter().map(|(label, _)| (*label).to_string()).collect() };
    let tray = cx.default_global::<Tray>();
    if let Some(icon) = &mut tray.icon {
        match icon.update(&tooltip, &menu) {
            Ok(()) => return true,
            Err(error) => log::warn!("updating Dove's tray icon: {error}"),
        }
        // Before a new one: dropping it takes the icon away.
        tray.icon = None;
    }
    let commands = tray.commands.clone();
    let made = OsTray::new(ICON, &tooltip, &menu, move |event| {
        let command = match event {
            Event::Open => Some(TrayCommand::Open),
            Event::Menu { x, y, scale } => Some(TrayCommand::Menu { x, y, scale }),
            Event::Item(ix) => ITEMS.get(ix).map(|(_, command)| *command),
        };
        if let (Some(commands), Some(command)) = (&commands, command) {
            let _ = commands.try_send(command);
        }
    });
    match made {
        Ok(icon) => {
            tray.icon = Some(icon);
            true
        }
        Err(error) => {
            log::warn!("putting Dove in the tray: {error}");
            false
        }
    }
}

/// "3 agents working in dove", "2 need you".
fn summary(cx: &App) -> Vec<String> {
    let tasks = tasks::all_tasks(cx);
    let agents: usize = tasks.iter().map(|task| task.working_agents()).sum();
    let mut projects: Vec<String> = tasks
        .iter()
        .filter(|task| task.working_agents() > 0)
        .map(|task| crate::spending::project_name(&task.session.read(cx).cwd().to_string_lossy()))
        .collect();
    projects.sort();
    projects.dedup();
    let needs = super::needs_count(cx);
    let mut lines = vec![working_line(agents, &projects)];
    if needs > 0 {
        lines.push(format!("{needs} need{} you", if needs == 1 { "s" } else { "" }));
    }
    lines
}

/// "3 agents working in dove"; the project only when they all work in one.
fn working_line(agents: usize, projects: &[String]) -> String {
    let line = match agents {
        0 => "No agents working".to_string(),
        1 => "1 agent working".to_string(),
        n => format!("{n} agents working"),
    };
    match projects {
        [project] if agents > 0 => format!("{line} in {project}"),
        _ => line,
    }
}

/// Dove leaves the tray: a window opened (whatever opened it), or it quits.
pub fn hide(cx: &mut App) {
    let tray = cx.default_global::<Tray>();
    tray.keep_once = false;
    tray.keep_paused = false;
    tray.shown = false;
    // Dropping it takes the icon away.
    tray.icon = None;
}

fn run(command: TrayCommand, cx: &mut App) {
    match command {
        TrayCommand::Open => reopen(cx),
        TrayCommand::Menu { x, y, scale } => open_menu(x, y, scale, cx),
        TrayCommand::PauseAgents => {
            cx.default_global::<Tray>().keep_paused = true;
            for task in tasks::all_tasks(cx) {
                if matches!(task.column, Column::Working | Column::NeedsYou) {
                    tasks::pause(&task.session, None, cx);
                }
            }
        }
        TrayCommand::PauseNotifications => super::pause(super::Pause::HourFromNow, cx),
        // As every Quit: open windows ask about unsaved files and agents first.
        TrayCommand::Quit => crate::projects::quit_then(
            |cx| {
                hide(cx);
                cx.quit();
            },
            cx,
        ),
    }
}

// ----- The menu -----

/// The card's width, and the room around it its shadow is drawn in.
const MENU_WIDTH: f32 = 300.;
const MENU_MARGIN: f32 = 24.;

/// The card's height with `lines` status lines: its border, the head, the
/// lines (10 above and below, 15 each, 5 between, a rule) and the four
/// items.
fn menu_height(lines: usize) -> f32 {
    let lines = lines.max(1) as f32;
    2. + 39. + (20. + 15. * lines + 5. * (lines - 1.) + 1.) + 31. + 31. + 32. + 32.
}

/// Open the tray's menu above the cursor at (`x`, `y`), its right edge at
/// the cursor as Windows places a tray's menu (the tray is at the bottom
/// right). It closes when it loses the focus, on Esc, or once an item ran.
fn open_menu(x: i32, y: i32, scale: f32, cx: &mut App) {
    close_menu(cx);
    let lines = summary(cx);
    let (width, height) = (MENU_WIDTH + 2. * MENU_MARGIN, menu_height(lines.len()) + 2. * MENU_MARGIN);
    let left = (x as f32 / scale - MENU_WIDTH - MENU_MARGIN).max(0.);
    let top = (y as f32 / scale - height + MENU_MARGIN).max(0.);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(left), px(top)), size(px(width), px(height))))),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        // The card draws its own corners and shadow.
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("dove".into()),
        ..WindowOptions::default()
    };
    match cx.open_window(options, |window, cx| cx.new(|cx| TrayMenu::new(lines, window, cx))) {
        Ok(handle) => cx.default_global::<Tray>().menu = Some(handle.into()),
        Err(err) => log::warn!("the tray's menu could not open: {err:#}"),
    }
}

fn close_menu(cx: &mut App) {
    if let Some(menu) = cx.default_global::<Tray>().menu.take() {
        let _ = menu.update(cx, |_, window, _| window.remove_window());
    }
}

/// The tray's menu: Dove, "window closed"; what the agents do; Open Dove,
/// Pause all agents, Pause notifications, Quit Dove.
struct TrayMenu {
    lines: Vec<String>,
    focus: FocusHandle,
    /// The menu had the focus: losing it now closes the menu. One that
    /// never got it (Windows kept another app in front) stays until an
    /// item or Esc closes it.
    had_focus: bool,
    _activation: Subscription,
}

impl TrayMenu {
    fn new(lines: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let activation = cx.observe_window_activation(window, |menu: &mut Self, window, cx| {
            if window.is_window_active() {
                menu.had_focus = true;
            } else if menu.had_focus {
                cx.defer(close_menu);
            }
        });
        TrayMenu { lines, focus, had_focus: window.is_window_active(), _activation: activation }
    }
}

impl Render for TrayMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let rule = t.surface_subtle;
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(39.))
            .pt(px(12.))
            .pb(px(10.))
            .px(px(14.))
            .border_b_1()
            .border_color(rule)
            .child(crate::kit::dove_tile(16., 4., 13.16, &t))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Dove"))
            .child(div().flex_1())
            .child(div().text_size(px(11.)).text_color(t.text_muted).child("window closed"));
        let status = div().flex().flex_col().gap(px(5.)).py(px(10.)).px(px(14.)).border_b_1().border_color(rule).children(
            self.lines.iter().enumerate().map(|(ix, line)| {
                // The first line says what works (green), the second what
                // needs you (yellow, its words too).
                let (dot, ink) = if ix == 0 { (t.green, t.text) } else { (t.yellow, t.yellow) };
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(15.))
                    .child(div().flex_none().size(px(7.)).rounded_full().bg(dot))
                    .child(div().text_size(px(12.)).text_color(ink).child(line.clone()))
            }),
        );
        let item = |id: &'static str, icon: IconName, icon_size: f32, height: f32, label: &'static str, command: TrayCommand| {
            div()
                .id(id)
                .control(accesskit::Role::MenuItem, label, &t)
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(height))
                .px(px(14.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .child(Icon::new(icon).size(px(icon_size)).text_color(t.text_secondary))
                .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                .on_click(move |_, _, cx| {
                    cx.defer(move |cx| {
                        close_menu(cx);
                        run(command, cx);
                    });
                })
        };
        div()
            .size_full()
            .p(px(MENU_MARGIN))
            .track_focus(&self.focus)
            .on_key_down(|event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.defer(close_menu);
                }
            })
            .child(
                crate::kit::popover(&t)
                    .w(px(MENU_WIDTH))
                    .bg(t.raised_bg)
                    .border_color(t.border_default)
                    .shadow(vec![t.drop_shadow(12., 32., 0xa0)])
                    .child(head)
                    .child(status)
                    .child(item("tray-open", IconName::ExternalLink, 13., 31., "Open Dove", TrayCommand::Open))
                    .child(item("tray-pause-agents", IconName::Pause, 14., 31., "Pause all agents", TrayCommand::PauseAgents))
                    .child(item(
                        "tray-pause-notifications",
                        IconName::Bell,
                        16.,
                        32.,
                        "Pause notifications",
                        TrayCommand::PauseNotifications,
                    ))
                    .child(item("tray-quit", IconName::X, 16., 32., "Quit Dove", TrayCommand::Quit)),
            )
    }
}

/// The count changed: the taskbar icon of every window, and the tray's
/// words. Deferred: a window being updated can't be reached from inside.
pub fn update(cx: &mut App) {
    cx.defer(|cx| {
        let count = if store::get::<bool>(ids::TASKBAR_COUNT, None) { super::needs_count(cx) } else { 0 };
        // The icon is gone and can't be made again: a window, so Dove
        // never runs with neither.
        if cx.try_global::<Tray>().is_some_and(|tray| tray.shown) && !show(cx) {
            reopen(cx);
        }
        if cx.try_global::<Tray>().and_then(|tray| tray.count) == Some(count) {
            return;
        }
        cx.default_global::<Tray>().count = Some(count);
        let description = dove_os::badge::text(count).map(|text| format!("{text} need you")).unwrap_or_default();
        for handle in crate::projects::project_windows(cx) {
            let _ = handle.update(cx, |_, window, _| set_count(window, count, &description));
        }
    });
}

/// Put `count` on `window`'s taskbar icon (the Dock's on macOS and Linux).
fn set_count(window: &Window, count: usize, description: &str) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    if let Err(error) = dove_os::badge::set_count(handle.as_raw(), count, description) {
        log::debug!("taskbar count: {error}");
    }
}

#[cfg(test)]
pub(crate) fn keep_flags(cx: &App) -> (bool, bool) {
    cx.try_global::<Tray>().map_or((false, false), |tray| (tray.keep_once, tray.keep_paused))
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn the_menu_says_where_agents_work_and_fits_its_lines() {
        assert_eq!(working_line(3, &["dove".to_owned()]), "3 agents working in dove");
        assert_eq!(working_line(2, &["dove".to_owned(), "shop".to_owned()]), "2 agents working", "several projects: none named");
        assert_eq!(working_line(0, &[]), "No agents working");
        // The design's card, with "N agents working" and "N need you".
        assert_eq!(menu_height(2), 223.);
    }

    #[test]
    fn idle_interrupted_sessions_do_not_keep_dove_in_tray() {
        use dove_agents::Status;

        assert!(!session_active(&Status::Interrupted, false, &[]));
        assert!(!session_active(&Status::Done, false, &[]));
        assert!(!session_active(&Status::Idle, false, &[]));
        assert!(!session_active(&Status::Exited, false, &[]));
        assert!(!session_active(&Status::Failed("err".into()), false, &[]));

        assert!(session_active(&Status::Starting, false, &[]));
        assert!(session_active(&Status::Working, false, &[]));
        assert!(session_active(&Status::NeedsYou, false, &[]));
        assert!(session_active(&Status::Interrupted, true, &[]));

        assert!(!should_keep_in_tray(true, false, false, true));
        assert!(should_keep_in_tray(true, false, true, true));
        assert!(!should_keep_in_tray(true, false, true, false));
        assert!(should_keep_in_tray(true, true, false, false));
        assert!(!should_keep_in_tray(false, true, true, true));
    }

    #[test]
    fn tray_idle_action_quits_when_agents_finish_after_toasts_flush() {
        // Still active or a window (such as the tray menu) is open -> stay.
        assert_eq!(idle_action_in_tray(true, true, true, false, false, false), TrayIdleAction::Stay);
        assert_eq!(idle_action_in_tray(true, false, false, false, false, false), TrayIdleAction::Stay);
        // Wait for pending Windows/Linux toast batch before quitting.
        assert_eq!(idle_action_in_tray(true, true, false, false, true, false), TrayIdleAction::Stay);
        // Once idle and flushed: quit on Windows/Linux; hide menu bar & stop LSPs on macOS.
        assert_eq!(idle_action_in_tray(true, true, false, false, false, false), TrayIdleAction::Quit);
        assert_eq!(idle_action_in_tray(true, true, false, false, false, true), TrayIdleAction::HideAndShutdownIdleLsp);
        // Explicitly paused on close: stay in tray but release idle LSPs.
        assert_eq!(idle_action_in_tray(true, true, false, true, false, false), TrayIdleAction::ShutdownIdleLsp);
    }

    #[test]
    fn pause_agents_from_tray_keeps_dove_paused_in_tray() {
        let cx = gpui_test::TestAppContext::single();
        let keep_paused = cx.update(|cx| {
            crate::agents::AgentStore::init(cx);
            cx.default_global::<Tray>().shown = true;
            run(TrayCommand::PauseAgents, cx);
            cx.global::<Tray>().keep_paused
        });
        assert!(keep_paused);
        assert_eq!(idle_action_in_tray(true, true, false, keep_paused, false, false), TrayIdleAction::ShutdownIdleLsp);
        assert_eq!(idle_action_in_tray(true, true, false, keep_paused, false, true), TrayIdleAction::ShutdownIdleLsp);
    }
}
