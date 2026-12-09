//! A notification-area icon talking to a hidden `DoveTray` window on the UI
//! thread. Automation can open the menu the way the shell does: post
//! `WM_APP + 0x646f` with `lParam` `WM_RBUTTONUP` to that window. When
//! Explorer starts again (after a crash), it says so with `TaskbarCreated`
//! and the icon is put back.

use std::{
    cell::{Cell, RefCell},
    marker::PhantomData,
    sync::Arc,
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        UI::{
            HiDpi::GetDpiForWindow,
            Shell::{ExtractIconExW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW},
            WindowsAndMessaging::{
                ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyIcon, GetCursorPos, HICON, MSGFLT_ALLOW,
                RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP,
                WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
            },
        },
    },
    core::{HSTRING, w},
};

use super::{Event, Menu};
use crate::{Error, Result};

const CALLBACK: u32 = WM_APP + 0x646f;
const ICON_ID: u32 = 0x7472;

thread_local! {
    static WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
    static ADDED: Cell<bool> = const { Cell::new(false) };
    static EVENTS: RefCell<Option<Arc<dyn Fn(Event) + Send + Sync>>> = const { RefCell::new(None) };
    /// The tooltip shown, for putting the icon back.
    static TIP: RefCell<String> = const { RefCell::new(String::new()) };
    /// The message Explorer broadcasts when it starts (0 until registered).
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

pub fn supported() -> bool {
    true
}

/// The icon; its state lives with the UI thread's hidden window.
pub struct Tray {
    _ui_thread: PhantomData<*const ()>,
}

impl Tray {
    pub fn new(_icon_png: &'static [u8], tooltip: &str, menu: &Menu, on_event: Box<dyn Fn(Event) + Send + Sync>) -> Result<Self> {
        EVENTS.with(|events| *events.borrow_mut() = Some(on_event.into()));
        let mut tray = Tray { _ui_thread: PhantomData };
        tray.update(tooltip, menu)?;
        Ok(tray)
    }

    /// Windows' menu is the app's own ([`Event::Menu`]): only the tooltip.
    pub fn update(&mut self, tooltip: &str, _: &Menu) -> Result<()> {
        let hwnd = window().ok_or_else(|| Error::Os(format!("the tray's window: {}", std::io::Error::last_os_error())))?;
        TIP.with(|tip| tooltip.clone_into(&mut tip.borrow_mut()));
        add(hwnd, tooltip)
    }
}

/// Put the icon in the tray with `tooltip`, or give the one there `tooltip`.
fn add(hwnd: HWND, tooltip: &str) -> Result<()> {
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
    copy_wide(&mut data.szTip, tooltip);
    let message = if ADDED.get() { NIM_MODIFY } else { NIM_ADD };
    // SAFETY: `data` names this thread's hidden window.
    let added = unsafe { Shell_NotifyIconW(message, &data) }.as_bool();
    if !icon.is_invalid() {
        // SAFETY: the shell copied the icon.
        let _ = unsafe { DestroyIcon(icon) };
    }
    if !added {
        return Err(Error::Os("adding the icon to the tray failed".into()));
    }
    ADDED.set(true);
    Ok(())
}

impl Drop for Tray {
    fn drop(&mut self) {
        EVENTS.with(|events| events.borrow_mut().take());
        let (Some(hwnd), true) = (WINDOW.get(), ADDED.get()) else { return };
        let data =
            NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: ICON_ID, ..Default::default() };
        // SAFETY: removes the icon `update` added.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        ADDED.set(false);
    }
}

fn send(event: Event) {
    let events = EVENTS.with(|events| events.borrow().clone());
    if let Some(events) = events {
        events(event);
    }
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
    // SAFETY: plain calls about the window just made. A dove run as
    // administrator hears Explorer's start only when it lets the message in.
    unsafe {
        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
        if created != 0 {
            let _ = ChangeWindowMessageFilterEx(hwnd, created, MSGFLT_ALLOW, None);
            TASKBAR_CREATED.set(created);
        }
    }
    WINDOW.set(Some(hwnd));
    Some(hwnd)
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Explorer started again with an empty tray: put the icon back while
    // there is one.
    if message != 0 && message == TASKBAR_CREATED.get() {
        if ADDED.get() {
            ADDED.set(false);
            let tooltip = TIP.with(|tip| tip.borrow().clone());
            if let Err(error) = add(hwnd, &tooltip) {
                log::warn!("putting the tray icon back: {error}");
            }
        }
        return LRESULT(0);
    }
    if message == CALLBACK {
        match (lparam.0 & 0xffff) as u32 {
            WM_LBUTTONUP => send(Event::Open),
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                let mut at = POINT::default();
                // SAFETY: plain calls about this thread's window. The shell
                // lets the tray's window take the front, so the menu's window
                // can take the focus from it.
                let dpi = unsafe {
                    let _ = GetCursorPos(&mut at);
                    let _ = SetForegroundWindow(hwnd);
                    GetDpiForWindow(hwnd)
                };
                send(Event::Menu { x: at.x, y: at.y, scale: dpi.max(96) as f32 / 96. });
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
