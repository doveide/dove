//! AppKit (`NSWindow`, `NSScreen`, `NSEvent`) and the window server
//! (`CGWindowList…`). Desktop units are points, from the top left of the
//! primary screen (Cocoa counts from its bottom left).

use std::ffi::c_void;

use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    string::{CFString, CFStringRef},
};
use core_graphics::{
    geometry::{CGPoint, CGRect, CGSize},
    window::{
        copy_window_info, create_image, kCGNullWindowID, kCGWindowBounds, kCGWindowImageBestResolution,
        kCGWindowImageBoundsIgnoreFraming, kCGWindowIsOnscreen, kCGWindowLayer, kCGWindowListExcludeDesktopElements,
        kCGWindowListOptionIncludingWindow, kCGWindowListOptionOnScreenOnly, kCGWindowName, kCGWindowOwnerPID,
    },
};
use objc2::{class, msg_send, runtime::AnyObject};
use objc2_foundation::{NSPoint, NSRect, NSSize, ns_string};

use super::{Handle, Icons, Image, Info, Monitor, Op, Rect, Shape, Through, WindowId};
use crate::{Error, Result};

// NSWindow, NSScreen and NSEvent: linked by GPUI too, but say so here.
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

/// `NSPopUpMenuWindowLevel`: above other apps' windows, as GPUI's pop-ups.
const TOPMOST_LEVEL: isize = 101;
const NORMAL_LEVEL: isize = 0;
/// `canJoinAllSpaces | stationary | ignoresCycle | fullScreenAuxiliary`: on
/// every Space, beside full-screen apps, out of the window cycle.
const TOPMOST_BEHAVIOR: usize = (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8);
/// `NSWindowStyleMaskNonactivatingPanel`.
const NONACTIVATING_PANEL: usize = 1 << 7;

pub fn supported(op: Op) -> bool {
    !matches!(op, Op::Region | Op::IconTheme)
}

fn ns_window(handle: Handle) -> Result<*mut AnyObject> {
    let Handle::AppKit(appkit) = handle else {
        return Err(Error::Unsupported("a window that isn't an AppKit window"));
    };
    let view = appkit.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: a live `NSView` GPUI handed out, used on the main thread.
    let window: *mut AnyObject = unsafe { msg_send![view, window] };
    if window.is_null() { Err(Error::Os("the view is in no window".into())) } else { Ok(window) }
}

fn is_panel(window: *mut AnyObject) -> bool {
    // SAFETY: a live `NSWindow`.
    unsafe { msg_send![window, isKindOfClass: class!(NSPanel)] }
}

/// The screens, the one with the menu bar first.
fn screens() -> Vec<*mut AnyObject> {
    // SAFETY: `+[NSScreen screens]` is an `NSArray` of `NSScreen`s.
    unsafe {
        let array: *mut AnyObject = msg_send![class!(NSScreen), screens];
        if array.is_null() {
            return Vec::new();
        }
        let count: usize = msg_send![array, count];
        (0..count).map(|index| msg_send![array, objectAtIndex: index]).collect()
    }
}

/// The primary screen's height, where Cocoa's y axis starts.
fn primary_height() -> f64 {
    screens().first().map_or(0., |&screen| {
        // SAFETY: a live `NSScreen`.
        let frame: NSRect = unsafe { msg_send![screen, frame] };
        frame.size.height
    })
}

/// A Cocoa rectangle (bottom-left origin) in desktop units.
fn from_cocoa(rect: NSRect, height: f64) -> Rect {
    Rect::new(
        rect.origin.x as f32,
        (height - rect.origin.y - rect.size.height) as f32,
        rect.size.width as f32,
        rect.size.height as f32,
    )
}

/// A rectangle in desktop units as Cocoa's (bottom-left origin).
fn to_cocoa(rect: Rect, height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(f64::from(rect.x), height - f64::from(rect.y) - f64::from(rect.h)),
        NSSize::new(f64::from(rect.w), f64::from(rect.h)),
    )
}

pub fn id(handle: Handle) -> Option<WindowId> {
    let window = ns_window(handle).ok()?;
    // SAFETY: a live `NSWindow`.
    let number: isize = unsafe { msg_send![window, windowNumber] };
    (number > 0).then_some(WindowId(number))
}

pub fn set_rect(handle: Handle, rect: Rect) -> Result<()> {
    let window = ns_window(handle)?;
    let content = to_cocoa(rect, primary_height());
    // SAFETY: a live `NSWindow`, on the main thread.
    unsafe {
        let frame: NSRect = msg_send![window, frameRectForContentRect: content];
        let _: () = msg_send![window, setFrame: frame, display: true];
    }
    Ok(())
}

pub fn set_region(_handle: Handle, _shapes: &[Shape]) -> Result<()> {
    Err(Error::Unsupported("window regions: an AppKit window takes the mouse everywhere or nowhere"))
}

pub fn set_topmost(handle: Handle, topmost: bool) -> Result<()> {
    let window = ns_window(handle)?;
    // SAFETY: a live `NSWindow`, on the main thread.
    unsafe {
        let behavior: usize = msg_send![window, collectionBehavior];
        let behavior = if topmost { behavior | TOPMOST_BEHAVIOR } else { behavior & !TOPMOST_BEHAVIOR };
        let _: () = msg_send![window, setCollectionBehavior: behavior];
        let _: () = msg_send![window, setLevel: if topmost { TOPMOST_LEVEL } else { NORMAL_LEVEL }];
    }
    Ok(())
}

pub fn show(handle: Handle, visible: bool) -> Result<()> {
    let window = ns_window(handle)?;
    // SAFETY: a live `NSWindow`, on the main thread.
    unsafe {
        if visible {
            let _: () = msg_send![window, orderFrontRegardless];
        } else {
            let _: () = msg_send![window, orderOut: std::ptr::null_mut::<AnyObject>()];
        }
    }
    Ok(())
}

/// Only a panel can stay inactive when clicked (GPUI's pop-ups are).
pub fn never_activate(handle: Handle) -> Result<()> {
    let window = ns_window(handle)?;
    if !is_panel(window) {
        return Err(Error::Unsupported("a window that isn't a panel always activates when clicked"));
    }
    // SAFETY: a live `NSPanel`, on the main thread.
    unsafe {
        let mask: usize = msg_send![window, styleMask];
        let _: () = msg_send![window, setStyleMask: mask | NONACTIVATING_PANEL];
        let _: () = msg_send![window, setBecomesKeyOnlyIfNeeded: true];
    }
    Ok(())
}

/// A non-activating panel takes the keyboard only when clicked where it
/// needs it, unless `activates`.
pub fn click_activates(handle: Handle, activates: bool) -> Result<()> {
    let window = ns_window(handle)?;
    if !is_panel(window) {
        return Err(Error::Unsupported("a window that isn't a panel always activates when clicked"));
    }
    // SAFETY: a live `NSPanel`, on the main thread.
    unsafe {
        let mask: usize = msg_send![window, styleMask];
        let _: () = msg_send![window, setStyleMask: mask | NONACTIVATING_PANEL];
        let _: () = msg_send![window, setBecomesKeyOnlyIfNeeded: !activates];
    }
    Ok(())
}

/// The window server passes the mouse to whatever is under the window, in
/// any app.
pub fn click_through(handle: Handle, _through: Through) -> Result<()> {
    let window = ns_window(handle)?;
    // SAFETY: a live `NSWindow`, on the main thread.
    unsafe {
        let _: () = msg_send![window, setIgnoresMouseEvents: true];
    }
    if let Some(id) = id(handle) {
        CLICK_THROUGH.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(id);
    }
    Ok(())
}

/// The windows [`click_through`] was applied to: the window list doesn't
/// tell them from the others.
static CLICK_THROUGH: std::sync::Mutex<Vec<WindowId>> = std::sync::Mutex::new(Vec::new());

pub fn passes_clicks(id: WindowId) -> bool {
    CLICK_THROUGH.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&id)
}

/// AppKit draws nothing behind a transparent window.
pub fn clear_backdrop(handle: Handle) -> Result<()> {
    ns_window(handle).map(drop)
}

pub fn monitors() -> Result<Vec<Monitor>> {
    let height = primary_height();
    let monitors = screens()
        .into_iter()
        .enumerate()
        .map(|(index, screen)| {
            // SAFETY: a live `NSScreen`; its description holds
            // `NSScreenNumber`, an `NSNumber`.
            unsafe {
                let frame: NSRect = msg_send![screen, frame];
                let visible: NSRect = msg_send![screen, visibleFrame];
                let description: *mut AnyObject = msg_send![screen, deviceDescription];
                let number: *mut AnyObject = msg_send![description, objectForKey: ns_string!("NSScreenNumber")];
                let id: u32 = if number.is_null() { index as u32 } else { msg_send![number, unsignedIntValue] };
                Monitor {
                    id: id.to_string(),
                    bounds: from_cocoa(frame, height),
                    work: from_cocoa(visible, height),
                    // Points are GPUI's logical pixels.
                    scale: 1.,
                    primary: index == 0,
                }
            }
        })
        .collect();
    Ok(monitors)
}

pub fn cursor() -> Result<(f32, f32)> {
    // SAFETY: `+[NSEvent mouseLocation]`, Cocoa coordinates.
    let point: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
    Ok((point.x as f32, (primary_height() - point.y) as f32))
}

/// The window list's dictionaries for `option` and `relative`.
fn window_list(option: u32, relative: u32) -> Vec<CFDictionary> {
    let Some(array) = copy_window_info(option, relative) else { return Vec::new() };
    array
        .iter()
        // SAFETY: each item of the window list is a `CFDictionary`.
        .map(|item| unsafe { CFDictionary::wrap_under_get_rule(*item as CFDictionaryRef) })
        .collect()
}

fn value(dict: &CFDictionary, key: CFStringRef) -> Option<CFType> {
    // SAFETY: `key` is one of the window server's constant keys.
    let key = unsafe { CFString::wrap_under_get_rule(key) };
    let item = dict.find(key.as_concrete_TypeRef().cast::<c_void>())?;
    // SAFETY: the dictionary's values are CF objects.
    Some(unsafe { CFType::wrap_under_get_rule(*item) })
}

fn bounds(dict: &CFDictionary) -> Option<Rect> {
    let rect = CGRect::from_dict_representation(&value(dict, unsafe { kCGWindowBounds })?.downcast::<CFDictionary>()?)?;
    Some(Rect::new(rect.origin.x as f32, rect.origin.y as f32, rect.size.width as f32, rect.size.height as f32))
}

fn number(dict: &CFDictionary, key: CFStringRef) -> Option<i64> {
    value(dict, key)?.downcast::<CFNumber>()?.to_i64()
}

/// The frontmost ordinary window belongs to another app and covers a whole
/// screen.
pub fn fullscreen_app() -> Result<bool> {
    let screens = monitors()?;
    let windows = window_list(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID);
    // SAFETY: the window server's constant keys.
    let (layer, owner) = unsafe { (kCGWindowLayer, kCGWindowOwnerPID) };
    let Some(front) = windows.iter().find(|window| number(window, layer) == Some(0)) else { return Ok(false) };
    if number(front, owner) == Some(i64::from(std::process::id())) {
        return Ok(false);
    }
    let Some(rect) = bounds(front) else { return Ok(false) };
    let same = |a: f32, b: f32| (a - b).abs() < 1.;
    Ok(screens.iter().any(|screen| {
        same(rect.x, screen.bounds.x) && same(rect.y, screen.bounds.y) && same(rect.w, screen.bounds.w) && same(rect.h, screen.bounds.h)
    }))
}

/// A process may read its own windows without the Screen Recording
/// permission. dove's windows have no title bar of the system's, so this is
/// the client area.
pub fn capture(window: WindowId) -> Result<Image> {
    // `CGRectNull`: the window's own bounds.
    let null = CGRect::new(&CGPoint::new(f64::INFINITY, f64::INFINITY), &CGSize::new(0., 0.));
    let image = create_image(
        null,
        kCGWindowListOptionIncludingWindow,
        window.0 as u32,
        kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution,
    )
    .ok_or_else(|| Error::Os("macOS returned no image of the window (is it minimized?)".into()))?;
    let (width, height, stride) = (image.width(), image.height(), image.bytes_per_row());
    if width == 0 || height == 0 || image.bits_per_pixel() != 32 {
        return Err(Error::Os("macOS returned an image of the window in a format dove can't read".into()));
    }
    let data = image.data();
    // Rows of premultiplied BGRA, each padded to `stride`: RGBA, opaque.
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in data.bytes().chunks(stride).take(height) {
        for pixel in row[..width * 4].as_chunks::<4>().0 {
            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
        }
    }
    Ok(Image { width: width as u32, height: height as u32, rgba })
}

pub fn info(window: WindowId) -> Option<Info> {
    let windows = window_list(kCGWindowListOptionIncludingWindow, window.0 as u32);
    let dict = windows.first()?;
    // SAFETY: the window server's constant keys.
    let (name, onscreen) = unsafe { (kCGWindowName, kCGWindowIsOnscreen) };
    let title = value(dict, name).and_then(|title| title.downcast::<CFString>()).map(|title| title.to_string());
    let visible = value(dict, onscreen).and_then(|shown| shown.downcast::<CFBoolean>()).is_some_and(bool::from);
    Some(Info { title: title.unwrap_or_default(), client: bounds(dict)?, visible })
}

pub fn attach_icons(_handle: Handle, _icons: &'static Icons, _light: bool) -> Result<()> {
    Err(Error::Unsupported("window icons: macOS shows the app bundle's icon"))
}

pub fn set_icon_theme(_light: bool) -> Result<()> {
    Err(Error::Unsupported("window icons: macOS shows the app bundle's icon"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cocoa counts up from the primary screen's bottom; desktop units down
    /// from its top. A screen above the primary one is at a negative y.
    #[test]
    fn cocoa_rectangles_flip_against_the_primary_screens_height() {
        let height = 900.;
        let window = Rect::new(10., 20., 100., 50.);
        let cocoa = to_cocoa(window, height);
        assert_eq!((cocoa.origin.x, cocoa.origin.y, cocoa.size.width, cocoa.size.height), (10., 830., 100., 50.));
        assert_eq!(from_cocoa(cocoa, height), window);
        let above = NSRect::new(NSPoint::new(-200., 900.), NSSize::new(1920., 1080.));
        assert_eq!(from_cocoa(above, height), Rect::new(-200., -1080., 1920., 1080.));
    }
}
