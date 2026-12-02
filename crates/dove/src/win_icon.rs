//! Window and taskbar icon that follows dove's theme.
//!
//! The exe embeds `dove-dark.ico` (cream bird on dark) as resource 1, which is
//! what Explorer, pinned shortcuts and gpui's window class show. Once a window
//! is open, [`attach`] swaps its `WM_SETICON` icons to the variant for dove's
//! theme (Ivory: `dove-light.ico`, Dusk: `dove-dark.ico`), and [`set_light`]
//! switches every open window when the theme changes.
//!
//! `SetWindowSubclass` (comctl32) on the window reloads the icons at the right
//! pixel size on `WM_DPICHANGED` and frees them on `WM_NCDESTROY`. comctl32
//! owns the subclass chain, so gpui's window proc is never replaced or bypassed
//! (every message is forwarded with `DefSubclassProc`), and the handler runs on
//! the thread that owns the HWND, which is also the thread gpui (and so
//! [`set_light`]) runs on: `WM_SETICON` and `DestroyIcon` need no cross-thread
//! hand-off.

/// Give `window` the icon for a light (`true`) or dark theme, and keep it
/// sized for the window's DPI.
#[cfg(windows)]
pub fn attach(window: &gpui_kit::Window, light: bool) {
    imp::attach(window, light);
}

/// Switch every attached window to the icon for a light (`true`) or dark theme.
#[cfg(windows)]
pub fn set_light(light: bool) {
    imp::set_light(light);
}

/// Taskbar icons are a Windows concept; elsewhere this does nothing.
#[cfg(not(windows))]
pub fn attach(_window: &gpui_kit::Window, _light: bool) {}

/// Taskbar icons are a Windows concept; elsewhere this does nothing.
#[cfg(not(windows))]
pub fn set_light(_light: bool) {}

#[cfg(windows)]
mod imp {
    use std::cell::{Cell, RefCell};

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Shell::{
        DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, DestroyIcon, HICON, ICON_BIG, ICON_SMALL, LR_DEFAULTCOLOR,
        LookupIconIdFromDirectoryEx, SendMessageW, WM_DPICHANGED, WM_NCDESTROY, WM_SETICON,
    };

    /// Cream bird on dark, for Dusk.
    const DARK_ICO: &[u8] = include_bytes!("../../../assets/brand/dove-dark.ico");
    /// Ink bird on ivory, for Ivory.
    const LIGHT_ICO: &[u8] = include_bytes!("../../../assets/brand/dove-light.ico");

    const SUBCLASS_ID: usize = 0x646f_7665; // "dove"
    const BASE_DPI: u32 = 96;
    /// `CreateIconFromResourceEx` format version for Win32 icons.
    const ICON_FORMAT_VERSION: u32 = 0x0003_0000;
    /// Upper bound on images per .ico; ours have six.
    const MAX_ICO_ENTRIES: usize = 16;

    thread_local! {
        /// Whether dove's theme is light, i.e. which icon windows should show.
        static LIGHT: Cell<bool> = const { Cell::new(false) };
        /// Every window with the subclass installed, until its `WM_NCDESTROY`.
        static WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    }

    /// The icons currently installed on one window. Lives behind the subclass's
    /// ref-data pointer from `SetWindowSubclass` until `WM_NCDESTROY`. Cells,
    /// because `WM_SETICON` re-enters the subclass proc while it is being used.
    struct WindowIcons {
        light: Cell<bool>,
        dpi: Cell<u32>,
        big: Cell<HICON>,
        small: Cell<HICON>,
    }

    impl Drop for WindowIcons {
        fn drop(&mut self) {
            destroy(self.big.get());
            destroy(self.small.get());
        }
    }

    pub(super) fn set_light(light: bool) {
        LIGHT.set(light);
        // `refresh` only sends `WM_SETICON`, which never reaches `WINDOWS`.
        WINDOWS.with_borrow(|windows| {
            for &hwnd in windows {
                if let Some(icons) = icons_of(hwnd) {
                    refresh(hwnd, icons);
                }
            }
        });
    }

    pub(super) fn attach(window: &gpui_kit::Window, light: bool) {
        LIGHT.set(light);
        let Some(hwnd) = hwnd_of(window) else {
            log::warn!("taskbar icon: window has no Win32 handle");
            return;
        };
        if let Some(icons) = icons_of(hwnd) {
            // Already attached.
            refresh(hwnd, icons);
            return;
        }
        unsafe {
            let icons = Box::into_raw(Box::new(WindowIcons {
                light: Cell::new(false),
                dpi: Cell::new(0),
                big: Cell::new(HICON(std::ptr::null_mut())),
                small: Cell::new(HICON(std::ptr::null_mut())),
            }));
            if !SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, icons as usize).as_bool()
            {
                // The class icon (dove-dark, from the exe) stays in place.
                log::warn!("taskbar icon: SetWindowSubclass failed");
                drop(Box::from_raw(icons));
                return;
            }
            WINDOWS.with_borrow_mut(|windows| windows.push(hwnd));
            refresh(hwnd, &*icons);
        }
    }

    /// The icons of a window with the subclass installed.
    fn icons_of<'a>(hwnd: HWND) -> Option<&'a WindowIcons> {
        let mut data = 0usize;
        unsafe {
            GetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, Some(&raw mut data))
                .as_bool()
                .then(|| &*(data as *const WindowIcons))
        }
    }

    fn hwnd_of(window: &gpui_kit::Window) -> Option<HWND> {
        // Fully qualified: `Window::window_handle` is also an inherent method.
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(HWND(win32.hwnd.get() as *mut _)),
            _ => None,
        }
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_DPICHANGED => {
                    // Let gpui adopt the new DPI first, then size the icons for it.
                    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                    refresh(hwnd, &*(data as *const WindowIcons));
                    result
                }
                WM_NCDESTROY => {
                    let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), id);
                    WINDOWS.with_borrow_mut(|windows| windows.retain(|&window| window != hwnd));
                    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                    drop(Box::from_raw(data as *mut WindowIcons));
                    result
                }
                _ => DefSubclassProc(hwnd, msg, wparam, lparam),
            }
        }
    }

    /// Install the icons for dove's theme and the window's DPI, unless they are
    /// already the ones installed.
    fn refresh(hwnd: HWND, icons: &WindowIcons) {
        let light = LIGHT.get();
        let dpi = match unsafe { GetDpiForWindow(hwnd) } {
            0 => BASE_DPI,
            dpi => dpi,
        };
        if !icons.big.get().is_invalid() && icons.light.get() == light && icons.dpi.get() == dpi {
            return;
        }

        let ico = if light { LIGHT_ICO } else { DARK_ICO };
        let (big, small) = match (load_icon(ico, scaled(32, dpi)), load_icon(ico, scaled(16, dpi))) {
            (Some(big), Some(small)) => (big, small),
            (big, small) => {
                log::warn!("taskbar icon: could not load the embedded .ico");
                if let Some(icon) = big.or(small) {
                    destroy(icon);
                }
                return;
            }
        };

        unsafe {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big.0 as isize)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small.0 as isize)),
            );
        }
        // The window now holds the new icons; the old ones are ours to free.
        destroy(icons.big.replace(big));
        destroy(icons.small.replace(small));
        icons.light.set(light);
        icons.dpi.set(dpi);
    }

    fn scaled(px: i32, dpi: u32) -> i32 {
        (px * dpi as i32 + BASE_DPI as i32 / 2) / BASE_DPI as i32
    }

    /// Resource-format icon directory (`GRPICONDIR`), WORD-aligned as resources are.
    #[repr(C, align(4))]
    struct GroupIconDir([u8; 6 + 14 * MAX_ICO_ENTRIES]);

    /// Pick the best image in an .ico file for `size` px and create an icon from it.
    ///
    /// `LookupIconIdFromDirectoryEx` reads the resource layout (`GRPICONDIR`,
    /// 14-byte entries ending in an id), not the .ico file layout (16-byte
    /// entries ending in a file offset), so the directory is rewritten into a
    /// stack buffer with ids `1..=n` and the chosen id is mapped back to the
    /// image's bytes.
    fn load_icon(ico: &[u8], size: i32) -> Option<HICON> {
        let header = ico.get(..6)?;
        let count = usize::from(u16::from_le_bytes([header[4], header[5]]));
        if count == 0 || count > MAX_ICO_ENTRIES {
            return None;
        }
        let entries = ico.get(6..6 + 16 * count)?;

        let mut dir = GroupIconDir([0; 6 + 14 * MAX_ICO_ENTRIES]);
        dir.0[..6].copy_from_slice(header);
        for (i, entry) in entries.as_chunks::<16>().0.iter().enumerate() {
            let out = &mut dir.0[6 + 14 * i..6 + 14 * (i + 1)];
            // Width, height, colours, reserved, planes, bit count, byte size.
            out[..12].copy_from_slice(&entry[..12]);
            out[12..].copy_from_slice(&(i as u16 + 1).to_le_bytes());
        }

        let id = unsafe {
            LookupIconIdFromDirectoryEx(dir.0.as_ptr(), true, size, size, LR_DEFAULTCOLOR)
        };
        let index = usize::try_from(id).ok()?.checked_sub(1)?;
        let entry = entries.get(16 * index..16 * (index + 1))?;
        let len = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
        let image = ico.get(offset..offset.checked_add(len)?)?;

        unsafe {
            CreateIconFromResourceEx(
                image,
                true,
                ICON_FORMAT_VERSION,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
        }
        .ok()
    }

    fn destroy(icon: HICON) {
        if !icon.is_invalid() {
            let _ = unsafe { DestroyIcon(icon) };
        }
    }
}
