//! The taskbar button's overlay icon (`ITaskbarList3`), drawn with GDI.

use std::{cell::RefCell, mem::ManuallyDrop};

use raw_window_handle::RawWindowHandle;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, RECT},
        Graphics::Gdi::{
            ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC,
            CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
            DrawTextW, FW_BOLD, HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx},
        UI::{
            Shell::{ITaskbarList3, TaskbarList},
            WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO},
        },
    },
    core::{HSTRING, w},
};

use crate::{Error, Result};

thread_local! {
    /// Never dropped: a thread-local's destructor runs inside
    /// `ExitProcess`, where releasing a COM object can wait forever on
    /// threads that are already gone (see `notify/windows.rs`).
    static TASKBAR: ManuallyDrop<RefCell<Option<ITaskbarList3>>> = const { ManuallyDrop::new(RefCell::new(None)) };
}

pub fn supported() -> bool {
    true
}

fn taskbar() -> Option<ITaskbarList3> {
    TASKBAR.with(|cell| {
        if cell.borrow().is_none() {
            // SAFETY: COM on this (the UI) thread; already initialised by
            // the platform, which this call then only counts.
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

pub fn set_count(window: RawWindowHandle, count: usize, description: &str) -> Result<()> {
    let RawWindowHandle::Win32(win32) = window else { return Err(Error::Unsupported("a taskbar count on a non-Win32 window")) };
    let hwnd = HWND(win32.hwnd.get() as *mut _);
    let taskbar = taskbar().ok_or_else(|| Error::Os("the taskbar list is unavailable".into()))?;
    let icon = super::text(count).as_deref().and_then(badge_icon).unwrap_or_default();
    let description = if count == 0 { "" } else { description };
    // SAFETY: the window is alive (the caller holds it); the taskbar copies
    // the icon, which is destroyed after.
    unsafe {
        let set = taskbar.SetOverlayIcon(hwnd, icon, &HSTRING::from(description));
        if !icon.is_invalid() {
            let _ = DestroyIcon(icon);
        }
        set.map_err(|error| Error::Os(error.message()))
    }
}

/// A 32px yellow disc with `text` in it, in the bar's dark ink, and a ring
/// of that ink around it (the design's badge, set apart from the icon under
/// it).
fn badge_icon(text: &str) -> Option<HICON> {
    const SIZE: i32 = 32;
    // The design's #ffd60a disc and #1c1c1e ink.
    let disc = [0xff_u8, 0xd6, 0x0a];
    let ink = [0x1c_u8, 0x1c, 0x1e];
    // SAFETY: GDI objects made, drawn into and freed here; the DIB's bits
    // are SIZE*SIZE pixels for as long as the bitmap lives.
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
        let coverage: Vec<u8> =
            std::slice::from_raw_parts(bits.cast::<u8>(), (SIZE * SIZE * 4) as usize).chunks(4).map(|px| px[1]).collect();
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
