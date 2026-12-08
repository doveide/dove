//! When the window is closed (Settings › Notifications › When the window
//! is closed; sheet 169739 "Window closed, agents still working"): with
//! agents still at work, Dove stays in the tray instead of quitting; the
//! tray's menu (the sheet's dark card) says what is going on and opens
//! Dove, pauses the agents or the notifications, or quits. And the taskbar
//! icon carries a count of what needs you.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::ids;
use crate::{
    settings::store,
    tasks::{self, Column},
    theme::tokens,
    kit::Control as _,
};

/// What the tray asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Open,
    /// Right click: the menu, at the cursor (screen pixels at `dpi`).
    Menu { x: i32, y: i32, dpi: u32 },
    PauseAgents,
    PauseNotifications,
    Quit,
}

/// Opens a window again once none is left (main's `reopen`).
type Reopen = Rc<dyn Fn(&mut App)>;

#[derive(Default)]
struct Tray {
    reopen: Option<Reopen>,
    /// Shown: the window was closed while agents worked.
    shown: bool,
    /// The last count put on the taskbar icon.
    count: Option<usize>,
    /// The menu's window, while it is open.
    menu: Option<AnyWindowHandle>,
    /// The window's close asked what agents do and the answer was to keep
    /// them working (or paused) in the tray: the next close keeps Dove
    /// running whatever Settings says.
    keep_once: bool,
}

impl Global for Tray {}

thread_local! {
    static COMMANDS: RefCell<Option<smol::channel::Sender<TrayCommand>>> = const { RefCell::new(None) };
}

pub fn init(cx: &mut App) {
    cx.default_global::<Tray>();
    let (sender, receiver) = smol::channel::unbounded::<TrayCommand>();
    COMMANDS.with(|commands| *commands.borrow_mut() = Some(sender));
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

/// Open a window again, from the tray.
pub fn reopen(cx: &mut App) {
    let reopen = cx.try_global::<Tray>().and_then(|tray| tray.reopen.clone());
    if let Some(reopen) = reopen {
        reopen(cx);
    }
    hide(cx);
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
    may_keep_running(main_instance) && imp::supported()
}

/// The window is closing and its agents are to go on (or wait, paused) in
/// the tray: the coming close keeps Dove running even when Settings ›
/// Notifications doesn't.
pub fn keep_on_close(cx: &mut App) {
    cx.default_global::<Tray>().keep_once = true;
}

/// The last window closed: keep running in the tray when agents are at
/// work and Settings says so (or the close asked and was told to keep
/// them). `false`: quit as usual. Once in the tray, Dove stays there (the
/// tray's menu closing is a window closing too) until it is opened again
/// or quit.
pub fn keep_running(cx: &mut App) -> bool {
    if cx.try_global::<Tray>().is_some_and(|tray| tray.shown) {
        return true;
    }
    let asked = cx.try_global::<Tray>().is_some_and(|tray| tray.keep_once);
    let working = tasks::tasks(cx).iter().any(|task| matches!(task.column, Column::Working | Column::NeedsYou));
    if !imp::supported() || !(asked || (working && store::get::<bool>(ids::TRAY, None))) {
        return false;
    }
    cx.default_global::<Tray>().shown = true;
    imp::show(&summary(cx).join(" · "));
    true
}

/// "3 agents working in dove", "2 need you".
fn summary(cx: &App) -> Vec<String> {
    let tasks = tasks::tasks(cx);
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

fn hide(cx: &mut App) {
    let tray = cx.default_global::<Tray>();
    tray.keep_once = false;
    if std::mem::take(&mut tray.shown) {
        imp::hide();
    }
}

fn run(command: TrayCommand, cx: &mut App) {
    match command {
        TrayCommand::Open => reopen(cx),
        TrayCommand::Menu { x, y, dpi } => open_menu(x, y, dpi, cx),
        TrayCommand::PauseAgents => {
            for task in tasks::tasks(cx) {
                if matches!(task.column, Column::Working | Column::NeedsYou) {
                    tasks::pause(&task.session, None, cx);
                }
            }
        }
        TrayCommand::PauseNotifications => super::pause(super::Pause::HourFromNow, cx),
        TrayCommand::Quit => {
            hide(cx);
            cx.quit();
        }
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
fn open_menu(x: i32, y: i32, dpi: u32, cx: &mut App) {
    close_menu(cx);
    let lines = summary(cx);
    let scale = dpi.max(96) as f32 / 96.;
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
        let rule = t.veil(0x0f);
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
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(16.))
                    .rounded(px(4.))
                    .bg(t.text)
                    .child(img(if t.dark { "brand/dove-mark-ink.png" } else { "brand/dove-mark-cream.png" }).w(px(14.)).h(px(13.))),
            )
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Dove"))
            .child(div().flex_1())
            .child(div().text_size(px(11.)).text_color(t.text_muted).child("window closed"));
        let status = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .py(px(10.))
            .px(px(14.))
            .border_b_1()
            .border_color(rule)
            .children(self.lines.iter().enumerate().map(|(ix, line)| {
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
            }));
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
                .hover(|this| this.bg(t.veil(0x0f)))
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
                    .border_color(t.veil(0x1a))
                    .shadow(vec![t.drop_shadow(12., 32., 0xa0)])
                    .child(head)
                    .child(status)
                    .child(item("tray-open", IconName::ExternalLink, 13., 31., "Open Dove", TrayCommand::Open))
                    .child(item("tray-pause-agents", IconName::Pause, 14., 31., "Pause all agents", TrayCommand::PauseAgents))
                    .child(item("tray-pause-notifications", IconName::Bell, 16., 32., "Pause notifications", TrayCommand::PauseNotifications))
                    .child(item("tray-quit", IconName::X, 16., 32., "Quit Dove", TrayCommand::Quit)),
            )
    }
}

/// The count changed: the taskbar icon of every window, and the tray's
/// words. Deferred: a window being updated can't be reached from inside.
pub fn update(cx: &mut App) {
    cx.defer(|cx| {
        let count = if store::get::<bool>(ids::TASKBAR_COUNT, None) { super::needs_count(cx) } else { 0 };
        if cx.try_global::<Tray>().is_some_and(|tray| tray.shown) {
            imp::show(&summary(cx).join(" · "));
        }
        if cx.try_global::<Tray>().and_then(|tray| tray.count) == Some(count) {
            return;
        }
        cx.default_global::<Tray>().count = Some(count);
        for handle in crate::projects::project_windows(cx) {
            let _ = handle.update(cx, |_, window, _| imp::set_count(window, count));
        }
    });
}

/// What the taskbar's badge says: nothing, the count, or "9+".
pub fn badge_text(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=9 => Some(count.to_string()),
        _ => Some("9+".into()),
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn supported() -> bool {
        false
    }
    pub fn show(_: &str) {}
    pub fn hide() {}
    pub fn set_count(_: &gpui_kit::Window, _: usize) {}
}

#[cfg(windows)]
mod imp {
    use std::{
        cell::{Cell, RefCell},
        mem::ManuallyDrop,
    };

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::{
        Win32::{
            Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
            Graphics::Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW,
                DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FW_BOLD,
                OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, ANTIALIASED_QUALITY, HGDIOBJ,
            },
            System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx},
            UI::{
                HiDpi::GetDpiForWindow,
                Shell::{
                    ExtractIconExW, ITaskbarList3, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                    Shell_NotifyIconW, TaskbarList,
                },
                WindowsAndMessaging::{
                    CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyIcon, GetCursorPos, HICON, ICONINFO, RegisterClassW,
                    SetForegroundWindow, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
                },
            },
        },
        core::{HSTRING, w},
    };

    use super::TrayCommand;

    const CALLBACK: u32 = WM_APP + 0x646f;
    const ICON_ID: u32 = 0x7472;

    thread_local! {
        static WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
        static ADDED: Cell<bool> = const { Cell::new(false) };
        /// Never dropped: a thread-local's destructor runs inside
        /// `ExitProcess`, where releasing a COM object can wait forever on
        /// threads that are already gone (see `toast.rs`).
        static TASKBAR: ManuallyDrop<RefCell<Option<ITaskbarList3>>> = const { ManuallyDrop::new(RefCell::new(None)) };
    }

    pub fn supported() -> bool {
        true
    }

    fn send(command: TrayCommand) {
        super::COMMANDS.with(|commands| {
            if let Some(commands) = commands.borrow().as_ref() {
                let _ = commands.try_send(command);
            }
        });
    }

    /// The hidden window the tray icon talks to.
    fn window() -> Option<HWND> {
        if let Some(hwnd) = WINDOW.get() {
            return Some(hwnd);
        }
        // SAFETY: registers a class whose procedure is below, and makes a
        // window of it that is never shown.
        let hwnd = unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(procedure), lpszClassName: w!("DoveTray"), ..Default::default() };
            RegisterClassW(&class);
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("DoveTray"), w!("Dove"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, None, None).ok()?
        };
        WINDOW.set(Some(hwnd));
        Some(hwnd)
    }

    unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if message == CALLBACK {
            match (lparam.0 & 0xffff) as u32 {
                WM_LBUTTONUP => send(TrayCommand::Open),
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let mut at = POINT::default();
                    // SAFETY: plain calls about this thread's window. The
                    // shell lets the tray's window take the front, so the
                    // menu's window can take the focus from it.
                    let dpi = unsafe {
                        let _ = GetCursorPos(&mut at);
                        let _ = SetForegroundWindow(hwnd);
                        GetDpiForWindow(hwnd)
                    };
                    send(TrayCommand::Menu { x: at.x, y: at.y, dpi });
                }
                _ => {}
            }
            return LRESULT(0);
        }
        // SAFETY: the default handling of every other message.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    fn copy_wide(target: &mut [u16], text: &str) {
        let room = target.len() - 1;
        for (slot, unit) in target.iter_mut().zip(text.encode_utf16().take(room).chain(std::iter::once(0))) {
            *slot = unit;
        }
    }

    /// Put Dove in the tray (or update it), `tip` under its icon.
    pub fn show(tip: &str) {
        let Some(hwnd) = window() else { return };
        let mut icon = HICON::default();
        if let Ok(exe) = std::env::current_exe() {
            // SAFETY: reads the exe's first icon into `icon`.
            unsafe {
                ExtractIconExW(&HSTRING::from(exe.as_os_str()), 0, None, Some(&mut icon), 1);
            }
        }
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        copy_wide(&mut data.szTip, &format!("Dove · {tip}"));
        let message = if ADDED.get() { NIM_MODIFY } else { NIM_ADD };
        // SAFETY: `data` names this thread's hidden window.
        if unsafe { Shell_NotifyIconW(message, &data) }.as_bool() {
            ADDED.set(true);
        } else {
            log::warn!("adding Dove to the tray failed");
        }
        if !icon.is_invalid() {
            // SAFETY: the shell copied the icon.
            let _ = unsafe { DestroyIcon(icon) };
        }
    }

    pub fn hide() {
        let (Some(hwnd), true) = (WINDOW.get(), ADDED.get()) else { return };
        let data = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: ICON_ID, ..Default::default() };
        // SAFETY: removes the icon `show` added.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        ADDED.set(false);
    }

    fn taskbar() -> Option<ITaskbarList3> {
        TASKBAR.with(|cell| {
            if cell.borrow().is_none() {
                // SAFETY: COM on this (the UI) thread; already initialised
                // by the platform, which this call then only counts.
                let list = unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()
                };
                if let Some(list) = &list {
                    // SAFETY: a fresh taskbar list.
                    let _ = unsafe { list.HrInit() };
                }
                *cell.borrow_mut() = list;
            }
            cell.borrow().clone()
        })
    }

    /// Put `count` on `window`'s taskbar icon (none for 0).
    pub fn set_count(window: &gpui_kit::Window, count: usize) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else { return };
        let hwnd = HWND(win32.hwnd.get() as *mut _);
        let Some(taskbar) = taskbar() else { return };
        let text = super::badge_text(count);
        let icon = text.as_deref().and_then(badge_icon).unwrap_or_default();
        let description = text.map(|text| format!("{text} need you")).unwrap_or_default();
        // SAFETY: the window is alive (it is being updated); the taskbar
        // copies the icon, which is destroyed after.
        unsafe {
            if let Err(error) = taskbar.SetOverlayIcon(hwnd, icon, &HSTRING::from(description)) {
                log::debug!("taskbar count: {error}");
            }
            if !icon.is_invalid() {
                let _ = DestroyIcon(icon);
            }
        }
    }

    /// A 32px yellow disc with `text` in it, in the bar's dark ink, and a
    /// ring of that ink around it (the design's badge, set apart from the
    /// icon under it).
    fn badge_icon(text: &str) -> Option<HICON> {
        const SIZE: i32 = 32;
        // The design's #ffd60a disc and #1c1c1e ink.
        let disc = [0xff_u8, 0xd6, 0x0a];
        let ink = [0x1c_u8, 0x1c, 0x1e];
        // SAFETY: GDI objects made, drawn into and freed here; the DIB's
        // bits are SIZE*SIZE pixels for as long as the bitmap lives.
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: SIZE,
                    biHeight: -SIZE,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            // The text, white on black, to read its coverage from.
            let dc = CreateCompatibleDC(None);
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let mask_text = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let old = SelectObject(dc, HGDIOBJ(mask_text.0));
            let font = CreateFontW(
                if text.len() > 1 { -19 } else { -23 },
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let old_font = SelectObject(dc, HGDIOBJ(font.0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00ff_ffff));
            let mut rect = RECT { left: 0, top: 0, right: SIZE, bottom: SIZE };
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(dc, &mut wide, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            let coverage: Vec<u8> = std::slice::from_raw_parts(bits.cast::<u8>(), (SIZE * SIZE * 4) as usize).chunks(4).map(|px| px[1]).collect();
            // The icon: the disc in its ring, the text blended over it.
            let mut colour_bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let colour = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut colour_bits, None, 0).ok()?;
            let pixels = std::slice::from_raw_parts_mut(colour_bits.cast::<u8>(), (SIZE * SIZE * 4) as usize);
            for (ix, px) in pixels.chunks_mut(4).enumerate() {
                let (x, y) = ((ix as i32 % SIZE) as f32 + 0.5, (ix as i32 / SIZE) as f32 + 0.5);
                let centre = SIZE as f32 / 2.;
                let distance = ((x - centre).powi(2) + (y - centre).powi(2)).sqrt();
                let alpha = (centre - distance + 0.5).clamp(0., 1.);
                // The outer 3px are the ring.
                let ring = (distance - (centre - 3.5)).clamp(0., 1.);
                let text = f32::from(coverage[ix]) / 255.;
                for channel in 0..3 {
                    // BGRA.
                    let (d, i) = (f32::from(disc[2 - channel]), f32::from(ink[2 - channel]));
                    let base = d + (i - d) * ring;
                    px[channel] = (base + (i - base) * text).round() as u8;
                }
                px[3] = (alpha * 255.).round() as u8;
            }
            let mask = CreateBitmap(SIZE, SIZE, 1, 1, None);
            let icon = CreateIconIndirect(&ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: colour }).ok();
            SelectObject(dc, old_font);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(mask_text.0));
            let _ = DeleteObject(HGDIOBJ(colour.0));
            let _ = DeleteObject(HGDIOBJ(mask.0));
            let _ = DeleteDC(dc);
            icon
        }
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn the_taskbar_badge_counts_to_nine() {
        assert_eq!(badge_text(0), None);
        assert_eq!(badge_text(2).as_deref(), Some("2"));
        assert_eq!(badge_text(12).as_deref(), Some("9+"));
    }

    #[test]
    fn the_menu_says_where_agents_work_and_fits_its_lines() {
        assert_eq!(working_line(3, &["dove".to_owned()]), "3 agents working in dove");
        assert_eq!(working_line(2, &["dove".to_owned(), "shop".to_owned()]), "2 agents working", "several projects: none named");
        assert_eq!(working_line(0, &[]), "No agents working");
        // The design's card, with "N agents working" and "N need you".
        assert_eq!(menu_height(2), 223.);
    }
}
