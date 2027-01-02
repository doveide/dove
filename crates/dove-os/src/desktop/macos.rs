//! The desktop on macOS: the window server's window list and images
//! (`CGWindowListCopyWindowInfo`, `CGWindowListCreateImage`), `CGEvent`
//! input, `NSPasteboard`, the Accessibility API (`AXUIElement`) for
//! elements, focus and dialogs, an event tap for the stop key.
//!
//! Coordinates are the global display space in points (the main display's
//! top left is 0,0), which windows, events and elements all share;
//! captures are taken at that nominal resolution so that their pixels are
//! those points too.
//!
//! Driving, elements and focus need the Accessibility permission, window
//! titles and captures the Screen Recording one: without them a call
//! fails with [`ACCESSIBILITY`] or [`SCREEN_RECORDING`].

use std::{
    ffi::c_void,
    ptr,
    sync::{
        Mutex, Once, PoisonError,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use core_foundation::{
    array::{CFArray, CFArrayRef},
    base::{CFGetTypeID, CFRelease, CFRetain, CFType, CFTypeID, CFTypeRef, TCFType},
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    runloop::{CFRunLoop, kCFRunLoopCommonModes},
    string::{CFString, CFStringRef},
};
use core_graphics::{
    display::CGDisplay,
    event::{
        CGEvent, CGEventField, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
        CGMouseButton, EventField, ScrollEventUnit,
    },
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::{CGPoint, CGRect, CGSize},
    window::{
        copy_window_info, kCGNullWindowID, kCGWindowImageBoundsIgnoreFraming, kCGWindowImageNominalResolution,
        kCGWindowListExcludeDesktopElements, kCGWindowListOptionAll, kCGWindowListOptionIncludingWindow, kCGWindowListOptionOnScreenOnly,
    },
};
use objc2::{
    Encode, Encoding, RefEncode, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_app_kit::{NSApplicationActivationOptions, NSImage, NSPasteboard, NSPasteboardTypeString, NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSRect, NSString};

use super::{
    Controls, Image, Key, Monitor, MouseButton, Node, Patience, Rect, TopWindow, VK_CONTROL, VK_MENU, VK_META, VK_SHIFT, Window, WindowId,
};
use crate::{Error, Result};

/// What a call that drives or reads another app says without the
/// Accessibility permission. An entry left by a build signed differently
/// looks switched on but doesn't count; Allow in dove's settings clears it.
const ACCESSIBILITY: &str = "dove needs the Accessibility permission to read and drive other apps: turn dove on in System \
Settings › Privacy & Security › Accessibility, then restart dove. If dove already looks on there, macOS kept that for another \
build of dove: click Allow in dove's Settings › Permissions, then turn it on again";
/// What a call that sees other apps' windows says without the Screen
/// Recording permission.
const SCREEN_RECORDING: &str = "dove needs the Screen Recording permission to see other apps' windows: turn dove on in \
System Settings › Privacy & Security › Screen & System Audio Recording, then restart dove. If dove already looks on there, \
macOS kept that for another build of dove: click Allow in dove's Settings › Permissions, turn it on again, then restart dove";

type AXUIElementRef = CFTypeRef;
type AXError = i32;
const AX_SUCCESS: AXError = 0;
/// The app didn't answer in time.
const AX_CANNOT_COMPLETE: AXError = -25204;
const AX_VALUE_CG_POINT: u32 = 1;
const AX_VALUE_CG_SIZE: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(element: AXUIElementRef, attribute: CFStringRef, value: *mut CFTypeRef) -> AXError;
    fn AXUIElementSetAttributeValue(element: AXUIElementRef, attribute: CFStringRef, value: CFTypeRef) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementCopyElementAtPosition(application: AXUIElementRef, x: f32, y: f32, element: *mut AXUIElementRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, seconds: f32) -> AXError;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
    /// The window server's id of an Accessibility window (private, and
    /// what every window manager for the Mac uses).
    fn _AXUIElementGetWindow(element: AXUIElementRef, id: *mut u32) -> AXError;
}

type CGImageRef = *const c_void;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGWindowListCreateImage(bounds: CGRect, list: u32, window: u32, options: u32) -> CGImageRef;
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGImageRelease(image: CGImageRef);
    fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
    fn CGColorSpaceRelease(space: *const c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const c_void,
        info: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(context: *mut c_void, rect: CGRect, image: CGImageRef);
    fn CGContextRelease(context: *mut c_void);
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
}

pub(super) fn check() -> Result<()> {
    Ok(())
}

/// A window's kind and elements are read through Accessibility.
pub(super) fn reads_windows() -> bool {
    unsafe { AXIsProcessTrusted() }
}

fn os(text: impl Into<String>) -> Error {
    Error::Os(text.into())
}

/// `Ok` with the Accessibility permission; else asks for it once (the
/// system's prompt lists dove in the settings) and says how to grant it.
fn trusted() -> Result<()> {
    if unsafe { AXIsProcessTrusted() } {
        return Ok(());
    }
    static ASKED: Once = Once::new();
    ASKED.call_once(|| {
        let key = CFString::from_static_string("AXTrustedCheckOptionPrompt");
        let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
        unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
    });
    Err(Error::Unsupported(ACCESSIBILITY))
}

/// `Ok` with the Screen Recording permission; else asks for it once.
fn may_record() -> Result<()> {
    if unsafe { CGPreflightScreenCaptureAccess() } {
        return Ok(());
    }
    static ASKED: Once = Once::new();
    ASKED.call_once(|| {
        unsafe { CGRequestScreenCaptureAccess() };
    });
    Err(Error::Unsupported(SCREEN_RECORDING))
}

// ---- the window list ----

/// A window as the window server lists it.
struct Info {
    id: u32,
    pid: i32,
    owner: String,
    name: Option<String>,
    layer: i64,
    bounds: Rect,
    onscreen: bool,
    alpha: f64,
}

fn rect_of(r: CGRect) -> Rect {
    Rect { x: r.origin.x.round() as i32, y: r.origin.y.round() as i32, w: r.size.width.round() as i32, h: r.size.height.round() as i32 }
}

fn cg_rect(r: Rect) -> CGRect {
    CGRect::new(&CGPoint::new(f64::from(r.x), f64::from(r.y)), &CGSize::new(f64::from(r.w), f64::from(r.h)))
}

fn number(dict: &CFDictionary<CFString, CFType>, key: &'static str) -> Option<f64> {
    dict.find(CFString::from_static_string(key))?.downcast::<CFNumber>()?.to_f64()
}

/// The windows `option` lists (relative to `window`), front to back.
fn infos(option: u32, window: u32) -> Vec<Info> {
    let Some(list) = copy_window_info(option, window) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let dict: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_get_rule(*item as CFDictionaryRef) };
            let text = |key: &'static str| {
                dict.find(CFString::from_static_string(key)).and_then(|value| value.downcast::<CFString>()).map(|s| s.to_string())
            };
            let bounds = dict.find(CFString::from_static_string("kCGWindowBounds"))?.downcast::<CFDictionary>()?;
            let bounds: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_get_rule(bounds.as_concrete_TypeRef()) };
            let side = |key| number(&bounds, key).unwrap_or_default().round() as i32;
            Some(Info {
                id: number(&dict, "kCGWindowNumber")? as u32,
                pid: number(&dict, "kCGWindowOwnerPID")? as i32,
                owner: text("kCGWindowOwnerName").unwrap_or_default(),
                name: text("kCGWindowName"),
                layer: number(&dict, "kCGWindowLayer").unwrap_or_default() as i64,
                bounds: Rect { x: side("X"), y: side("Y"), w: side("Width"), h: side("Height") },
                onscreen: dict
                    .find(CFString::from_static_string("kCGWindowIsOnscreen"))
                    .and_then(|value| value.downcast::<CFBoolean>())
                    .is_some_and(bool::from),
                alpha: number(&dict, "kCGWindowAlpha").unwrap_or(1.0),
            })
        })
        .collect()
}

/// Window `id` as the window server lists it.
fn info(id: WindowId) -> Option<Info> {
    let id = u32::try_from(id).ok().filter(|id| *id != 0)?;
    infos(kCGWindowListOptionIncludingWindow, id).into_iter().find(|info| info.id == id)
}

/// The app in front.
fn frontmost_pid() -> Option<i32> {
    autoreleasepool(|_| NSWorkspace::sharedWorkspace().frontmostApplication().map(|app| app.processIdentifier()))
}

pub(super) fn windows() -> Result<Vec<Window>> {
    let recording = may_record().is_ok();
    if !recording {
        // Titles come from the Accessibility API then; without either
        // permission the list says nothing worth listing.
        trusted().map_err(|_| Error::Unsupported(SCREEN_RECORDING))?;
    }
    let me = std::process::id() as i32;
    let front = frontmost_pid();
    let mut foreground_found = false;
    // Each app is asked for its windows once, and only an app with a window
    // to ask about (a title to read, an off-screen window): one that doesn't
    // answer would cost its wait for every window.
    let mut apps: Vec<(i32, Vec<(u32, Ax)>)> = Vec::new();
    Ok(infos(kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements, kCGNullWindowID)
        .into_iter()
        .filter(|info| info.layer == 0)
        .map(|info| {
            let title = match info.name.clone() {
                Some(name) if recording => name,
                _ => app_window(&mut apps, info.pid, info.id).and_then(|ax| ax.string("AXTitle")).unwrap_or_default(),
            };
            let foreground = !foreground_found && info.onscreen && Some(info.pid) == front;
            foreground_found |= foreground;
            Window {
                id: info.id as isize,
                title,
                dove: info.pid == me || super::is_dove(&info.owner),
                process: info.owner,
                pid: info.pid as u32,
                bounds: info.bounds,
                visible: info.onscreen && info.alpha > 0.0,
                minimized: !info.onscreen
                    && app_window(&mut apps, info.pid, info.id).is_some_and(|ax| ax.bool("AXMinimized") == Some(true)),
                foreground,
            }
        })
        .collect())
}

/// How long a listing waits for an app's answer, in seconds.
const LISTING_PATIENCE: f32 = 0.25;

/// Window `id` of process `pid` as Accessibility reads it, the process's
/// windows asked for once into `apps`.
fn app_window(apps: &mut Vec<(i32, Vec<(u32, Ax)>)>, pid: i32, id: u32) -> Option<Ax> {
    let ix = match apps.iter().position(|(of, _)| *of == pid) {
        Some(ix) => ix,
        None => {
            apps.push((pid, ax_windows(pid)));
            apps.len() - 1
        }
    };
    apps[ix].1.iter().find(|(of, _)| *of == id).map(|(_, ax)| ax.clone())
}

/// Process `pid`'s windows as Accessibility reads them, by window id, each
/// waiting [`LISTING_PATIENCE`] at most for an answer.
fn ax_windows(pid: i32) -> Vec<(u32, Ax)> {
    if unsafe { !AXIsProcessTrusted() } {
        return Vec::new();
    }
    let app = Ax::application(pid);
    unsafe { AXUIElementSetMessagingTimeout(app.0, LISTING_PATIENCE) };
    app.children("AXWindows")
        .into_iter()
        .filter_map(|window| {
            unsafe { AXUIElementSetMessagingTimeout(window.0, LISTING_PATIENCE) };
            Some((window.window_id()?, window))
        })
        .collect()
}

pub(super) fn monitors() -> Result<Vec<Monitor>> {
    let main = CGDisplay::main().id;
    let mut list: Vec<Monitor> = CGDisplay::active_displays()
        .map_err(|error| os(format!("Can't list the displays (error {error}).")))?
        .into_iter()
        .map(|id| Monitor { rect: rect_of(CGDisplay::new(id).bounds()), primary: id == main })
        .collect();
    list.sort_by_key(|monitor| (!monitor.primary, monitor.rect.x, monitor.rect.y));
    Ok(list)
}

pub(super) fn exists(id: WindowId) -> bool {
    info(id).is_some()
}

pub(super) fn frame(id: WindowId) -> Option<Rect> {
    info(id).filter(|info| info.onscreen).map(|info| info.bounds).filter(|bounds| !bounds.is_empty())
}

/// Largest icon side read.
const ICON_SIDE: usize = 64;

/// A Core Graphics image, as an Objective-C method returns it.
#[repr(transparent)]
struct CGImageReturn(CGImageRef);

unsafe impl Encode for CGImageReturn {
    const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
}

unsafe impl RefEncode for CGImageReturn {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

pub(super) fn icon(id: WindowId) -> Option<Image> {
    let pid = info(id)?.pid;
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
        let image: Retained<NSImage> = app.icon()?;
        // SAFETY: `CGImageForProposedRect:context:hints:` takes optional
        // arguments and returns an image the pool owns, drawn before it
        // drains.
        let cg: CGImageReturn = unsafe {
            msg_send![&*image, CGImageForProposedRect: ptr::null_mut::<NSRect>(), context: ptr::null_mut::<AnyObject>(), hints: ptr::null_mut::<AnyObject>()]
        };
        if cg.0.is_null() {
            return None;
        }
        let mut rgba = draw(cg.0, ICON_SIDE, ICON_SIDE)?;
        // Straight alpha, as PNGs want it.
        for pixel in rgba.as_chunks_mut::<4>().0 {
            let alpha = u32::from(pixel[3]);
            if alpha > 0 && alpha < 255 {
                for channel in &mut pixel[..3] {
                    *channel = (u32::from(*channel) * 255 / alpha).min(255) as u8;
                }
            }
        }
        Some(Image { width: ICON_SIDE as u32, height: ICON_SIDE as u32, rgba })
    })
}

/// `image` drawn into `width`×`height` RGBA pixels (premultiplied).
fn draw(image: CGImageRef, width: usize, height: usize) -> Option<Vec<u8>> {
    /// `kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big`: R, G, B, A.
    const RGBA: u32 = 1 | (4 << 12);
    if width == 0 || height == 0 {
        return None;
    }
    let mut pixels = vec![0u8; width * height * 4];
    // SAFETY: the context draws into `pixels`, which outlives it.
    unsafe {
        let space = CGColorSpaceCreateDeviceRGB();
        let context = CGBitmapContextCreate(pixels.as_mut_ptr().cast(), width, height, 8, width * 4, space, RGBA);
        CGColorSpaceRelease(space);
        if context.is_null() {
            return None;
        }
        let whole = CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(width as f64, height as f64));
        CGContextDrawImage(context, whole, image);
        CGContextRelease(context);
    }
    Some(pixels)
}

/// What `list`/`window` show of `area`, opaque, a pixel per point.
fn capture(area: Rect, list: u32, window: u32) -> Result<Image> {
    if area.is_empty() {
        return Err(os("Nothing to capture: the area is empty."));
    }
    may_record()?;
    let options = kCGWindowImageBoundsIgnoreFraming | kCGWindowImageNominalResolution;
    // SAFETY: the image is released once drawn.
    unsafe {
        let image = CGWindowListCreateImage(cg_rect(area), list, window, options);
        if image.is_null() {
            return Err(os("Can't read the screen."));
        }
        let (width, height) = (CGImageGetWidth(image), CGImageGetHeight(image));
        let pixels = draw(image, width, height);
        CGImageRelease(image);
        let mut rgba = pixels.ok_or_else(|| os("Can't read the screen."))?;
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        Ok(Image { width: width as u32, height: height as u32, rgba })
    }
}

pub(super) fn capture_screen(area: Rect) -> Result<Image> {
    capture(area, kCGWindowListOptionOnScreenOnly, kCGNullWindowID)
}

pub(super) fn capture_window(window: &Window, area: Rect) -> Result<Image> {
    // The window alone, also where another covers it.
    capture(area, kCGWindowListOptionIncludingWindow, window.id as u32)
}

pub(super) fn print_window(id: WindowId) -> Option<Image> {
    let info = info(id)?;
    capture(info.bounds, kCGWindowListOptionIncludingWindow, info.id).ok()
}

// ---- Accessibility ----

/// An Accessibility element, owned.
pub(super) struct Ax(AXUIElementRef);

// Accessibility elements are Core Foundation objects, usable from any
// thread.
unsafe impl Send for Ax {}
unsafe impl Sync for Ax {}

impl Clone for Ax {
    fn clone(&self) -> Self {
        Self(unsafe { CFRetain(self.0) })
    }
}

impl Drop for Ax {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

pub(super) type Element = Ax;

impl Ax {
    fn application(pid: i32) -> Self {
        Self(unsafe { AXUIElementCreateApplication(pid) })
    }

    fn system_wide() -> Self {
        Self(unsafe { AXUIElementCreateSystemWide() })
    }

    /// `value` when it is an element (retained).
    fn from_value(value: &CFType) -> Option<Self> {
        let raw = value.as_CFTypeRef();
        (unsafe { CFGetTypeID(raw) == AXUIElementGetTypeID() }).then(|| Self(unsafe { CFRetain(raw) }))
    }

    fn attr_or(&self, name: &str) -> std::result::Result<CFType, AXError> {
        let name = CFString::new(name);
        let mut value: CFTypeRef = ptr::null();
        let error = unsafe { AXUIElementCopyAttributeValue(self.0, name.as_concrete_TypeRef(), &raw mut value) };
        if error == AX_SUCCESS && !value.is_null() { Ok(unsafe { CFType::wrap_under_create_rule(value) }) } else { Err(error) }
    }

    fn attr(&self, name: &str) -> Option<CFType> {
        self.attr_or(name).ok()
    }

    fn string(&self, name: &str) -> Option<String> {
        self.attr(name)?.downcast::<CFString>().map(|text| text.to_string())
    }

    fn bool(&self, name: &str) -> Option<bool> {
        self.attr(name)?.downcast::<CFBoolean>().map(bool::from)
    }

    fn element(&self, name: &str) -> Option<Ax> {
        Self::from_value(&self.attr(name)?)
    }

    fn children(&self, name: &str) -> Vec<Ax> {
        let Some(array) = self.attr(name).and_then(|value| value.downcast::<CFArray>()) else {
            return Vec::new();
        };
        array
            .iter()
            .filter_map(|item| {
                let raw = *item as CFTypeRef;
                (unsafe { CFGetTypeID(raw) == AXUIElementGetTypeID() }).then(|| Self(unsafe { CFRetain(raw) }))
            })
            .collect()
    }

    fn value_of<T: Default>(&self, name: &str, kind: u32) -> Option<T> {
        let value = self.attr(name)?;
        if unsafe { CFGetTypeID(value.as_CFTypeRef()) != AXValueGetTypeID() } {
            return None;
        }
        let mut out = T::default();
        unsafe { AXValueGetValue(value.as_CFTypeRef(), kind, (&raw mut out).cast()) }.then_some(out)
    }

    pub(super) fn bounds(&self) -> Result<Rect> {
        let at = self.value_of::<CGPoint>("AXPosition", AX_VALUE_CG_POINT);
        let size = self.value_of::<CGSize>("AXSize", AX_VALUE_CG_SIZE);
        match (at, size) {
            (Some(at), Some(size)) => Ok(rect_of(CGRect::new(&at, &size))),
            _ => Err(os("Accessibility couldn't read the element: it is gone.")),
        }
    }

    fn set(&self, name: &str, value: &CFType) -> AXError {
        let name = CFString::new(name);
        unsafe { AXUIElementSetAttributeValue(self.0, name.as_concrete_TypeRef(), value.as_CFTypeRef()) }
    }

    fn perform(&self, action: &str) -> AXError {
        let action = CFString::new(action);
        unsafe { AXUIElementPerformAction(self.0, action.as_concrete_TypeRef()) }
    }

    fn actions(&self) -> Vec<String> {
        let mut names: CFArrayRef = ptr::null();
        if unsafe { AXUIElementCopyActionNames(self.0, &raw mut names) } != AX_SUCCESS || names.is_null() {
            return Vec::new();
        }
        let names: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(names) };
        names.iter().map(|name| name.to_string()).collect()
    }

    fn window_id(&self) -> Option<u32> {
        let mut id = 0u32;
        (unsafe { _AXUIElementGetWindow(self.0, &raw mut id) } == AX_SUCCESS && id != 0).then_some(id)
    }

    fn raw_role(&self) -> (String, Option<String>) {
        (self.string("AXRole").unwrap_or_default(), self.string("AXSubrole"))
    }

    pub(super) fn role(&self) -> &'static str {
        let (role, subrole) = self.raw_role();
        role_name(&role, subrole.as_deref())
    }

    pub(super) fn name(&self) -> String {
        let (role, _) = self.raw_role();
        name_of(self, &role)
    }

    pub(super) fn is_password(&self) -> bool {
        self.string("AXSubrole").as_deref() == Some("AXSecureTextField")
    }

    pub(super) fn focus(&self) -> Result<()> {
        match self.set("AXFocused", &CFBoolean::true_value().as_CFType()) {
            AX_SUCCESS => Ok(()),
            error => Err(os(format!("Accessibility couldn't focus the element (error {error})."))),
        }
    }

    /// Press it through its actions (no pointer).
    pub(super) fn press(&self) -> Option<&'static str> {
        let actions = self.actions();
        let has = |name: &str| actions.iter().any(|action| action == name);
        if has("AXPress") && self.perform("AXPress") == AX_SUCCESS {
            return Some(if matches!(self.role(), "CheckBox" | "RadioButton") { "Toggled" } else { "Invoked" });
        }
        if has("AXPick") && self.perform("AXPick") == AX_SUCCESS {
            return Some("Selected");
        }
        if self.set("AXSelected", &CFBoolean::true_value().as_CFType()) == AX_SUCCESS {
            return Some("Selected");
        }
        // Elsewhere (a text field) AXShowMenu is the context menu, not what
        // a click does.
        if has("AXShowMenu") && expands_by_menu(&self.raw_role().0) && self.perform("AXShowMenu") == AX_SUCCESS {
            return Some("Expanded");
        }
        None
    }

    /// Accessibility has no clickable point: the middle.
    pub(super) fn click_point(&self) -> Option<(i32, i32)> {
        self.bounds().ok().filter(|bounds| !bounds.is_empty()).map(|bounds| bounds.center())
    }
}

/// Whether an element of Accessibility role `role` opens its list through
/// `AXShowMenu`, as a click on it does.
fn expands_by_menu(role: &str) -> bool {
    matches!(role, "AXPopUpButton" | "AXMenuButton" | "AXComboBox" | "AXMenuBarItem")
}

/// UI Automation's name for an Accessibility role.
fn role_name(role: &str, subrole: Option<&str>) -> &'static str {
    match (role, subrole) {
        ("AXRadioButton", Some("AXTabButton")) => "TabItem",
        ("AXWindow", Some("AXDialog" | "AXSystemDialog")) => "Window",
        (_, Some("AXSearchField")) => "Edit",
        ("AXButton" | "AXDisclosureTriangle" | "AXColorWell" | "AXMenuButton", _) => "Button",
        ("AXCheckBox", _) => "CheckBox",
        ("AXRadioButton", _) => "RadioButton",
        ("AXTextField" | "AXTextArea" | "AXDateField" | "AXTimeField", _) => "Edit",
        ("AXComboBox" | "AXPopUpButton", _) => "ComboBox",
        ("AXStaticText" | "AXHeading", _) => "Text",
        ("AXLink", _) => "Hyperlink",
        ("AXImage", _) => "Image",
        ("AXWindow" | "AXSheet" | "AXDrawer", _) => "Window",
        ("AXApplication", _) => "Window",
        ("AXGroup" | "AXRadioGroup" | "AXLayoutArea" | "AXLayoutItem", _) => "Group",
        ("AXScrollArea" | "AXSplitGroup" | "AXBrowser", _) => "Pane",
        ("AXScrollBar", _) => "ScrollBar",
        ("AXSplitter", _) => "Separator",
        ("AXToolbar", _) => "ToolBar",
        ("AXMenuBar", _) => "MenuBar",
        ("AXMenu", _) => "Menu",
        ("AXMenuItem" | "AXMenuBarItem", _) => "MenuItem",
        ("AXList", _) => "List",
        ("AXTable", _) => "Table",
        ("AXOutline", _) => "Tree",
        ("AXRow", Some("AXOutlineRow")) => "TreeItem",
        ("AXRow", _) => "ListItem",
        ("AXCell", _) => "DataItem",
        ("AXColumn", _) => "HeaderItem",
        ("AXSlider", _) => "Slider",
        ("AXIncrementor" | "AXStepper", _) => "Spinner",
        ("AXProgressIndicator" | "AXBusyIndicator" | "AXLevelIndicator", _) => "ProgressBar",
        ("AXValueIndicator", _) => "Thumb",
        ("AXTabGroup", _) => "Tab",
        ("AXWebArea", _) => "Document",
        ("AXHelpTag", _) => "ToolTip",
        _ => "Element",
    }
}

/// What an element is called: its title, else its description, else (a
/// label's) its text.
fn name_of(ax: &Ax, role: &str) -> String {
    let some = |text: Option<String>| text.filter(|text| !text.is_empty());
    some(ax.string("AXTitle"))
        .or_else(|| some(ax.string("AXDescription")))
        .or_else(|| if role == "AXStaticText" { some(ax.string("AXValue")) } else { None })
        .unwrap_or_default()
}

/// How long the Accessibility API waits for an app's answer.
fn be_patient(patience: Patience) {
    let seconds = match patience {
        Patience::Driving => 5.0,
        Patience::Glance => 0.5,
    };
    unsafe { AXUIElementSetMessagingTimeout(Ax::system_wide().0, seconds) };
}

/// Process `pid`'s Accessibility window that is window server window `id`.
fn ax_window(pid: i32, id: u32) -> Option<Ax> {
    if unsafe { !AXIsProcessTrusted() } {
        return None;
    }
    Ax::application(pid).children("AXWindows").into_iter().find(|window| window.window_id() == Some(id))
}

/// Elements read of one tree at most.
const MAX_NODES: usize = 20_000;
/// Levels read of one tree at most (an app's tree may loop).
const MAX_DEPTH: usize = 60;

fn node(ax: &Ax, budget: &mut usize, depth: usize) -> Node {
    *budget = budget.saturating_sub(1);
    let (raw_role, subrole) = ax.raw_role();
    let role = role_name(&raw_role, subrole.as_deref());
    let password = subrole.as_deref() == Some("AXSecureTextField");
    let raw_value = if password || raw_role == "AXStaticText" { None } else { ax.attr("AXValue") };
    let (value, toggled) = match role {
        "CheckBox" => (None, raw_value.as_ref().and_then(|value| value.downcast::<CFNumber>()).and_then(|n| n.to_i64()).map(|n| n == 1)),
        _ => (raw_value.and_then(|value| value.downcast::<CFString>()).map(|text| text.to_string()).filter(|text| !text.is_empty()), None),
    };
    let mut children = Vec::new();
    if depth < MAX_DEPTH {
        for child in ax.children("AXChildren") {
            if *budget == 0 {
                break;
            }
            children.push(node(&child, budget, depth + 1));
        }
    }
    Node {
        role,
        name: name_of(ax, &raw_role),
        value,
        rect: ax.bounds().unwrap_or_default(),
        focused: ax.bool("AXFocused") == Some(true),
        enabled: ax.bool("AXEnabled") != Some(false),
        password,
        toggled,
        focusable: matches!(
            role,
            "Edit" | "Button" | "CheckBox" | "RadioButton" | "ComboBox" | "List" | "Table" | "Tree" | "Slider" | "Hyperlink" | "TabItem"
        ),
        children,
        element: super::Element(ax.clone()),
    }
}

pub(super) fn ui_tree(id: WindowId, patience: Patience) -> Result<Node> {
    trusted()?;
    be_patient(patience);
    let info = info(id).ok_or_else(|| os(format!("Window {id} is gone.")))?;
    let window = ax_window(info.pid, info.id).ok_or_else(|| os("Accessibility couldn't reach the window."))?;
    let mut budget = MAX_NODES;
    Ok(node(&window, &mut budget, 0))
}

pub(super) fn element_tree(element: &Ax) -> Result<Node> {
    trusted()?;
    be_patient(Patience::Driving);
    let mut budget = MAX_NODES;
    Ok(node(element, &mut budget, 0))
}

pub(super) fn element_at(point: (i32, i32)) -> Option<Ax> {
    if unsafe { !AXIsProcessTrusted() } {
        return None;
    }
    let mut element: AXUIElementRef = ptr::null();
    let error = unsafe { AXUIElementCopyElementAtPosition(Ax::system_wide().0, point.0 as f32, point.1 as f32, &raw mut element) };
    (error == AX_SUCCESS && !element.is_null()).then(|| Ax(element))
}

pub(super) fn focused_element() -> Option<Ax> {
    if unsafe { !AXIsProcessTrusted() } {
        return None;
    }
    Ax::system_wide().element("AXFocusedUIElement")
}

// ---- focus and hits ----

/// The window that has the keyboard focus: the front app's focused
/// window, as the window server's id, and its title.
fn focused_window() -> Option<(i32, Option<u32>, String)> {
    let pid = frontmost_pid()?;
    let window = Ax::application(pid).element("AXFocusedWindow");
    let id = window.as_ref().and_then(Ax::window_id);
    let title = window.and_then(|window| window.string("AXTitle")).unwrap_or_default();
    Some((pid, id, title))
}

/// Whether a window of `pid` with id `id` belongs to `window`: it is the
/// window, or a sheet, dialog, menu or popup of its app over it (not
/// another of its documents that overlaps it).
fn belongs(pid: i32, id: Option<u32>, window: &Window) -> bool {
    if pid as u32 != window.pid {
        return false;
    }
    match id {
        Some(id) if id as isize == window.id => true,
        Some(id) => info(id as isize).is_some_and(|other| {
            other.layer != 0
                || (window.bounds.contains(other.bounds.center())
                    && ax_window(pid, id).is_some_and(|ax| {
                        let (role, subrole) = ax.raw_role();
                        over_its_window(&role, subrole.as_deref())
                    }))
        }),
        None => false,
    }
}

/// Whether a window of Accessibility role `role` (and `subrole`) is one its
/// app shows over another of its windows, not a window of its own.
fn over_its_window(role: &str, subrole: Option<&str>) -> bool {
    matches!(role, "AXSheet" | "AXDrawer" | "AXPopover") || matches!(subrole, Some("AXDialog" | "AXSystemDialog" | "AXFloatingWindow"))
}

pub(super) fn foreground_is(window: &Window) -> Result<()> {
    trusted()?;
    match focused_window() {
        Some((pid, id, _)) if belongs(pid, id, window) => Ok(()),
        Some((_, _, title)) => Err(os(format!("The focus is on \"{title}\", not {}", window.describe()))),
        None => Err(os(format!("Nothing has the focus, not even {}", window.describe()))),
    }
}

fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn focus(window: &Window) -> Result<()> {
    trusted()?;
    if foreground_is(window).is_ok() {
        return Ok(());
    }
    let pid = window.pid as i32;
    let ax = ax_window(pid, window.id as u32);
    if let Some(ax) = &ax {
        let _ = ax.set("AXMinimized", &CFBoolean::false_value().as_CFType());
        let _ = ax.set("AXMain", &CFBoolean::true_value().as_CFType());
        let _ = ax.perform("AXRaise");
    }
    autoreleasepool(|_| {
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            #[allow(deprecated)]
            app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
        }
    });
    if !wait_for(Duration::from_millis(500), || foreground_is(window).is_ok())
        && let Some(ax) = &ax
    {
        let _ = Ax::application(pid).set("AXFrontmost", &CFBoolean::true_value().as_CFType());
        let _ = ax.perform("AXRaise");
    }
    if wait_for(Duration::from_millis(500), || foreground_is(window).is_ok()) {
        Ok(())
    } else {
        foreground_is(window).map_err(|error| {
            os(format!(
                "macOS didn't let me bring {} to the front. {error}. Name an `element` to click into it first, or ask the \
                 user to bring it forward.",
                window.describe()
            ))
        })
    }
}

/// The window a click at `point` lands on: the front one there, dove's own
/// ones that let clicks through left out (the outline), unless `window` is
/// dove's.
fn window_at(point: (i32, i32), window: &Window) -> Option<Info> {
    let me = std::process::id() as i32;
    infos(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID).into_iter().find(|info| {
        info.alpha > 0.0
            && info.layer < 1000
            && info.bounds.contains(point)
            && (info.pid != me || window.pid == me as u32 || !crate::window::passes_clicks(crate::window::WindowId(info.id as isize)))
            && !info.owner.is_empty()
    })
}

pub(super) fn reaches(window: &Window, point: (i32, i32)) -> bool {
    window_at(point, window).is_some_and(|hit| belongs(hit.pid, Some(hit.id), window))
}

pub(super) fn point_on(window: &Window, point: (i32, i32)) -> Result<()> {
    if reaches(window, point) {
        return Ok(());
    }
    let _ = focus(window);
    match window_at(point, window) {
        Some(hit) if belongs(hit.pid, Some(hit.id), window) => Ok(()),
        None => Err(os(format!(
            "That point of {} is off-screen; move the window on screen or act on an element with an action.",
            window.describe()
        ))),
        Some(hit) => Err(os(format!(
            "That point is covered by \"{}\" ({}), not {}; nothing was done.",
            hit.name.unwrap_or_default(),
            hit.owner,
            window.describe()
        ))),
    }
}

// ---- input ----

/// The mouse button held by [`mouse_button`], which makes moves drags.
static HELD: Mutex<Option<MouseButton>> = Mutex::new(None);

fn source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|()| os("Can't create input events."))
}

fn pointer() -> Result<CGPoint> {
    Ok(CGEvent::new(source()?).map_err(|()| os("Can't read the pointer."))?.location())
}

fn post(event: std::result::Result<CGEvent, ()>) -> Result<()> {
    event.map_err(|()| os("Can't create input events."))?.post(CGEventTapLocation::HID);
    Ok(())
}

fn cg_button(button: MouseButton) -> CGMouseButton {
    match button {
        MouseButton::Left => CGMouseButton::Left,
        MouseButton::Right => CGMouseButton::Right,
        MouseButton::Middle => CGMouseButton::Center,
    }
}

pub(super) fn move_pointer(point: (i32, i32)) -> Result<()> {
    trusted()?;
    let at = CGPoint::new(f64::from(point.0), f64::from(point.1));
    let held = *HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let (kind, button) = match held {
        Some(MouseButton::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
        Some(MouseButton::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
        Some(MouseButton::Middle) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
        None => (CGEventType::MouseMoved, CGMouseButton::Left),
    };
    post(CGEvent::new_mouse_event(source()?, kind, at, button))?;
    // The event is posted, not handled, by the time `post` returns: give
    // the window server a moment to move the pointer.
    let there = || pointer().is_ok_and(|now| (now.x - at.x).abs() <= 2.0 && (now.y - at.y).abs() <= 2.0);
    if !wait_for(Duration::from_millis(100), there) {
        return Err(os("macOS didn't let me move the pointer. Nothing was clicked."));
    }
    Ok(())
}

fn button_event(button: MouseButton, down: bool, nth: u32) -> Result<()> {
    let kind = match (button, down) {
        (MouseButton::Left, true) => CGEventType::LeftMouseDown,
        (MouseButton::Left, false) => CGEventType::LeftMouseUp,
        (MouseButton::Right, true) => CGEventType::RightMouseDown,
        (MouseButton::Right, false) => CGEventType::RightMouseUp,
        (MouseButton::Middle, true) => CGEventType::OtherMouseDown,
        (MouseButton::Middle, false) => CGEventType::OtherMouseUp,
    };
    let event = CGEvent::new_mouse_event(source()?, kind, pointer()?, cg_button(button)).map_err(|()| os("Can't create input events."))?;
    event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, i64::from(nth.max(1)));
    event.post(CGEventTapLocation::HID);
    Ok(())
}

pub(super) fn click(button: MouseButton, nth: u32) -> Result<()> {
    trusted()?;
    button_event(button, true, nth)?;
    button_event(button, false, nth)
}

pub(super) fn mouse_button(button: MouseButton, down: bool) -> Result<()> {
    trusted()?;
    *HELD.lock().unwrap_or_else(PoisonError::into_inner) = down.then_some(button);
    button_event(button, down, 1)
}

/// Lines one wheel notch scrolls, as on Windows.
const NOTCH_LINES: i32 = 3;

pub(super) fn scroll(horizontal: bool, forward: bool) -> Result<()> {
    trusted()?;
    // Positive scrolls up (and left).
    let lines = if forward { -NOTCH_LINES } else { NOTCH_LINES };
    let (vertical, sideways) = if horizontal { (0, lines) } else { (lines, 0) };
    post(CGEvent::new_scroll_event(source()?, ScrollEventUnit::LINE, 2, vertical, sideways, 0))
}

/// `kVK_Return`, `kVK_Tab`.
const MAC_RETURN: u16 = 0x24;
const MAC_TAB: u16 = 0x30;

fn key_event(code: u16, down: bool, flags: CGEventFlags, text: Option<&str>) -> Result<()> {
    let event = CGEvent::new_keyboard_event(source()?, code, down).map_err(|()| os("Can't create input events."))?;
    event.set_flags(flags);
    if let Some(text) = text {
        event.set_string(text);
    }
    event.post(CGEventTapLocation::HID);
    Ok(())
}

pub(super) fn type_text(text: &str) -> Result<()> {
    trusted()?;
    for c in text.chars() {
        let (code, typed) = match c {
            '\n' | '\r' => (MAC_RETURN, None),
            '\t' => (MAC_TAB, None),
            c => (0, Some(c.to_string())),
        };
        key_event(code, true, CGEventFlags::empty(), typed.as_deref())?;
        key_event(code, false, CGEventFlags::empty(), typed.as_deref())?;
    }
    Ok(())
}

/// The Mac key code (`kVK_…`) of a virtual-key code.
fn mac_key(vk: u16) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09,
        0x0D, 0x07, 0x10, 0x06,
    ];
    const DIGITS: [u16; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
    const F_KEYS: [u16; 20] =
        [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A];
    Some(match vk {
        0x41..=0x5A => LETTERS[usize::from(vk - 0x41)],
        0x30..=0x39 => DIGITS[usize::from(vk - 0x30)],
        0x70..=0x83 => F_KEYS[usize::from(vk - 0x70)],
        0x0D => MAC_RETURN,
        0x09 => MAC_TAB,
        0x1B => 0x35,
        0x20 => 0x31,
        0x08 => 0x33,
        0x2E => 0x75,
        0x2D => 0x72,
        0x24 => 0x73,
        0x23 => 0x77,
        0x21 => 0x74,
        0x22 => 0x79,
        0x25 => 0x7B,
        0x26 => 0x7E,
        0x27 => 0x7C,
        0x28 => 0x7D,
        0x14 => 0x39,
        0xBB => 0x18,
        0xBD => 0x1B,
        VK_SHIFT => 0x38,
        VK_CONTROL => 0x3B,
        VK_MENU => 0x3A,
        VK_META => 0x37,
        _ => return None,
    })
}

fn flag(modifier: u16) -> CGEventFlags {
    match modifier {
        VK_SHIFT => CGEventFlags::CGEventFlagShift,
        VK_CONTROL => CGEventFlags::CGEventFlagControl,
        VK_MENU => CGEventFlags::CGEventFlagAlternate,
        VK_META => CGEventFlags::CGEventFlagCommand,
        _ => CGEventFlags::empty(),
    }
}

pub(super) fn press(mods: &[u16], key: Key) -> Result<()> {
    trusted()?;
    let (code, shift, text) = chord_key(&LAYOUT.lock().unwrap_or_else(PoisonError::into_inner), key)?;
    let mut mods = mods.to_vec();
    if shift && !mods.contains(&VK_SHIFT) {
        mods.push(VK_SHIFT);
    }
    let mut flags = CGEventFlags::empty();
    for &modifier in &mods {
        flags |= flag(modifier);
        key_event(mac_key(modifier).unwrap_or_default(), true, flags, None)?;
    }
    key_event(code, true, flags, text.as_deref())?;
    key_event(code, false, flags, text.as_deref())?;
    for &modifier in mods.iter().rev() {
        flags.remove(flag(modifier));
        key_event(mac_key(modifier).unwrap_or_default(), false, flags, None)?;
    }
    Ok(())
}

// ---- the keyboard layout ----
//
// A shortcut is the key the layout types its letter with: ⌘A is key Q's
// position on AZERTY. The Text Input Sources API traps off the main
// thread, so dove reads the layout there ([`read_keyboard_layout`]) and
// chords use what it read.

/// A key of a keyboard layout: the character it types, its key code, and
/// whether Shift is held for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutKey {
    c: char,
    code: u16,
    shift: bool,
}

/// The current layout's keys as last read; empty until read (the fixed US
/// key codes of [`mac_key`] then).
static LAYOUT: Mutex<Vec<LayoutKey>> = Mutex::new(Vec::new());

/// The key codes of a Mac keyboard's typing keys (`kVK_ANSI_A` to
/// `kVK_ANSI_Grave`, ISO's extra key included).
const TYPING_KEYS: std::ops::Range<u16> = 0..0x33;

/// The keys of a layout `translate` reads (a key code and Shift to the
/// character it types): each character with its first key, without Shift
/// where it can.
fn layout_keys(translate: impl Fn(u16, bool) -> Option<char>) -> Vec<LayoutKey> {
    let mut keys: Vec<LayoutKey> = Vec::new();
    for shift in [false, true] {
        for code in TYPING_KEYS {
            if let Some(c) = translate(code, shift).filter(|c| !c.is_control())
                && !keys.iter().any(|key| key.c == c)
            {
                keys.push(LayoutKey { c, code, shift });
            }
        }
    }
    keys
}

/// The key code `key` is pressed with on `layout`, whether Shift goes with
/// it, and the text its event carries. A letter or digit is the key that
/// types it without Shift (else the US key's place); a character is the key
/// that types it.
fn chord_key(layout: &[LayoutKey], key: Key) -> Result<(u16, bool, Option<String>)> {
    let find = |c: char| layout.iter().find(|key| key.c == c);
    match key {
        Key::Vk(vk @ (0x30..=0x39 | 0x41..=0x5A)) => {
            let typed = find(char::from(vk as u8).to_ascii_lowercase()).filter(|key| !key.shift).map(|key| key.code);
            Ok((typed.or_else(|| mac_key(vk)).unwrap_or_default(), false, None))
        }
        Key::Vk(vk) => Ok((mac_key(vk).ok_or_else(|| os(format!("Key 0x{vk:02X} has no key on a Mac keyboard.")))?, false, None)),
        Key::Char(c) => match find(c) {
            Some(key) => Ok((key.code, key.shift, Some(c.to_string()))),
            None if layout.is_empty() => Ok((0, false, Some(c.to_string()))),
            None => Err(os(format!("`{c}` has no key on this keyboard layout; use op `type`."))),
        },
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: CFStringRef;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: CFStringRef) -> *const c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        code: u16,
        action: u16,
        modifiers: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        length: *mut usize,
        chars: *mut u16,
    ) -> i32;
}

unsafe extern "C" {
    /// Non-zero on the main thread (libSystem).
    fn pthread_main_np() -> i32;
}

/// `kUCKeyActionDown`, `kUCKeyTranslateNoDeadKeysMask`, and Shift
/// (`shiftKey >> 8`) as `UCKeyTranslate` takes them.
const UC_KEY_DOWN: u16 = 0;
const UC_NO_DEAD_KEYS: u32 = 1;
const UC_SHIFT: u32 = 0x02;

/// Read the current keyboard layout for the chords to come. Does nothing
/// off the main thread (a test's).
pub(super) fn read_keyboard_layout() {
    if unsafe { pthread_main_np() } == 0 {
        return;
    }
    // SAFETY: the main thread; the source is released after its layout
    // data was read.
    let keys = unsafe {
        let source = TISCopyCurrentKeyboardLayoutInputSource();
        if source.is_null() {
            return;
        }
        let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        let keys = if data.is_null() {
            Vec::new()
        } else {
            let layout = core_foundation::data::CFDataGetBytePtr(data as core_foundation::data::CFDataRef).cast::<c_void>();
            let kind = u32::from(LMGetKbdType());
            layout_keys(|code, shift| {
                let (mut dead, mut length, mut chars) = (0u32, 0usize, [0u16; 4]);
                let modifiers = if shift { UC_SHIFT } else { 0 };
                let status = UCKeyTranslate(
                    layout,
                    code,
                    UC_KEY_DOWN,
                    modifiers,
                    kind,
                    UC_NO_DEAD_KEYS,
                    &raw mut dead,
                    chars.len(),
                    &raw mut length,
                    chars.as_mut_ptr(),
                );
                (status == 0 && length == 1).then(|| char::from_u32(u32::from(chars[0]))).flatten()
            })
        };
        CFRelease(source.cast_const());
        keys
    };
    *LAYOUT.lock().unwrap_or_else(PoisonError::into_inner) = keys;
}

// ---- clipboard ----

pub(super) fn clipboard_text() -> Result<Option<String>> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        Ok(board.stringForType(unsafe { NSPasteboardTypeString }).map(|text| text.to_string()))
    })
}

pub(super) fn set_clipboard_text(text: &str) -> Result<()> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        if board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString }) {
            Ok(())
        } else {
            Err(os("Can't set the clipboard."))
        }
    })
}

// ---- another program's dialogs ----

pub(super) fn top_windows(pids: &[u32]) -> Vec<TopWindow> {
    let trusted = unsafe { AXIsProcessTrusted() };
    let mut apps: Vec<(i32, Vec<Ax>)> = Vec::new();
    infos(kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements, kCGNullWindowID)
        .into_iter()
        .filter(|info| info.layer == 0 && pids.binary_search(&(info.pid as u32)).is_ok())
        .map(|info| {
            let mut top = TopWindow {
                id: info.id as isize,
                pid: info.pid as u32,
                title: info.name.clone().unwrap_or_default(),
                shown: info.onscreen && !info.bounds.is_empty() && info.alpha > 0.0,
                ..TopWindow::default()
            };
            if trusted {
                let ix = match apps.iter().position(|(pid, _)| *pid == info.pid) {
                    Some(ix) => ix,
                    None => {
                        apps.push((info.pid, Ax::application(info.pid).children("AXWindows")));
                        apps.len() - 1
                    }
                };
                if let Some(ax) = apps[ix].1.iter().find(|ax| ax.window_id() == Some(info.id)) {
                    let (role, subrole) = ax.raw_role();
                    let button = |name: &str| ax.element(name).is_some_and(|button| button.bool("AXEnabled") != Some(false));
                    if top.title.is_empty() {
                        top.title = ax.string("AXTitle").unwrap_or_default();
                    }
                    top.class = subrole.clone().unwrap_or(role.clone());
                    top.caption = role == "AXSheet"
                        || matches!(subrole.as_deref(), Some("AXStandardWindow" | "AXDialog" | "AXSystemDialog" | "AXFloatingWindow"));
                    top.sizes = button("AXMinimizeButton") || button("AXZoomButton");
                    top.tool = subrole.as_deref() == Some("AXFloatingWindow");
                    top.owned = role == "AXSheet" || ax.element("AXParent").is_some_and(|parent| parent.raw_role().0 == "AXWindow");
                    top.modal = ax.bool("AXModal") == Some(true) || role == "AXSheet";
                }
            }
            top
        })
        .collect()
}

pub(super) fn is_open(id: WindowId) -> bool {
    info(id).is_some_and(|info| info.onscreen)
}

pub(super) fn controls(id: WindowId, until: Instant) -> Option<Controls> {
    let info = info(id)?;
    // A window has no child controls apart from its elements: whether its
    // app answers at all is what there is to know before reading those.
    let unanswered = unsafe { AXIsProcessTrusted() } && {
        let app = Ax::application(info.pid);
        let left = until.saturating_duration_since(Instant::now()).as_secs_f32().min(0.2);
        unsafe { AXUIElementSetMessagingTimeout(app.0, left.max(0.01)) };
        app.attr_or("AXRole").err() == Some(AX_CANNOT_COMPLETE) || left <= 0.0
    };
    Some(Controls { controls: Vec::new(), default: None, unanswered })
}

pub(super) fn outranks(_pid: u32) -> bool {
    // macOS has no integrity levels: an app run as root is listed, pictured
    // and driven as any other.
    false
}

// ---- the stop key ----
//
// An event tap on a thread of its own sees every key; while the key is
// held, Esc goes to the handler and not to the app in front.

/// Esc's key code (`kVK_Escape`).
const MAC_ESCAPE: i64 = 0x35;

static HOLD: AtomicBool = AtomicBool::new(false);
/// The tap's mach port, to enable it again when the system turned it off.
static TAP: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
/// The tap's thread runs (or is starting); cleared when it couldn't make
/// the tap, so that the next hold tries again (the permission granted
/// since).
static STARTED: AtomicBool = AtomicBool::new(false);

pub(super) fn hold_stop_key(hold: bool) {
    HOLD.store(hold, Ordering::SeqCst);
    if hold && !STARTED.swap(true, Ordering::SeqCst) {
        start_tap();
    }
    // Off while nothing drives: the tap sees no key then.
    let tap = TAP.load(Ordering::SeqCst);
    if !tap.is_null() {
        unsafe { CGEventTapEnable(tap, hold) };
    }
}

fn start_tap() {
    let spawned = thread::Builder::new().name("dove-esc-tap".into()).spawn(|| {
        let tap = CGEventTap::new(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            vec![CGEventType::KeyDown, CGEventType::KeyUp],
            |_, kind, event| {
                if matches!(kind, CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput) {
                    let tap = TAP.load(Ordering::SeqCst);
                    if !tap.is_null() && HOLD.load(Ordering::SeqCst) {
                        unsafe { CGEventTapEnable(tap, true) };
                    }
                    return None;
                }
                let esc = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE as CGEventField) == MAC_ESCAPE;
                if esc && HOLD.load(Ordering::SeqCst) {
                    if matches!(kind, CGEventType::KeyDown) {
                        super::stop_key_pressed();
                    }
                    // Swallowed: nothing reaches the app in front.
                    event.set_type(CGEventType::Null);
                }
                None
            },
        );
        let Ok(tap) = tap else {
            log::warn!("Esc can't stop input driving: no event tap (dove lacks the Accessibility permission)");
            STARTED.store(false, Ordering::SeqCst);
            return;
        };
        let Ok(source) = tap.mach_port.create_runloop_source(0) else {
            log::warn!("Esc can't stop input driving: the event tap has no run loop source");
            STARTED.store(false, Ordering::SeqCst);
            return;
        };
        CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopCommonModes });
        tap.enable();
        let port = tap.mach_port.as_concrete_TypeRef() as *mut c_void;
        TAP.store(port, Ordering::SeqCst);
        // Released while the tap was being made.
        if !HOLD.load(Ordering::SeqCst) {
            unsafe { CGEventTapEnable(port, false) };
        }
        CFRunLoop::run_current();
    });
    if let Err(error) = spawned {
        log::warn!("can't start the Esc tap thread: {error}");
        STARTED.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_read_as_ui_automation_names_them() {
        assert_eq!(role_name("AXButton", None), "Button");
        assert_eq!(role_name("AXTextField", Some("AXSecureTextField")), "Edit");
        assert_eq!(role_name("AXRadioButton", Some("AXTabButton")), "TabItem");
        assert_eq!(role_name("AXStaticText", None), "Text");
        assert_eq!(role_name("AXSomethingNew", None), "Element");
    }

    #[test]
    fn virtual_keys_map_to_mac_key_codes() {
        assert_eq!(mac_key(b'A' as u16), Some(0x00));
        assert_eq!(mac_key(b'S' as u16), Some(0x01));
        assert_eq!(mac_key(b'Z' as u16), Some(0x06));
        assert_eq!(mac_key(b'0' as u16), Some(0x1D));
        assert_eq!(mac_key(0x70), Some(0x7A), "F1");
        assert_eq!(mac_key(VK_META), Some(0x37));
        assert_eq!(mac_key(0x5D), None, "no menu key");
    }

    #[test]
    fn chords_are_the_keys_the_layout_types_them_with() {
        // French AZERTY: A and Q, Z and W swapped, `,` on the M key, digits
        // with Shift.
        let azerty = layout_keys(|code, shift| match (code, shift) {
            (0x00, false) => Some('q'),
            (0x0C, false) => Some('a'),
            (0x0D, false) => Some('z'),
            (0x06, false) => Some('w'),
            (0x12, false) => Some('&'),
            (0x12, true) => Some('1'),
            (0x2E, false) => Some(','),
            (0x2E, true) => Some('?'),
            (0x24, _) => Some('\r'),
            _ => None,
        });
        assert!(!azerty.iter().any(|key| key.c == '\r'), "no control characters");
        let vk = |c: u8| Key::Vk(u16::from(c));
        assert_eq!(chord_key(&azerty, vk(b'A')).unwrap(), (0x0C, false, None), "⌘A is not ⌘Q");
        assert_eq!(chord_key(&azerty, vk(b'W')).unwrap(), (0x06, false, None), "⌘W is not ⌘Z");
        assert_eq!(chord_key(&azerty, vk(b'Q')).unwrap(), (0x00, false, None));
        assert_eq!(chord_key(&azerty, vk(b'1')).unwrap(), (0x12, false, None), "a digit typed with Shift: its key");
        assert_eq!(chord_key(&azerty, Key::Char(',')).unwrap(), (0x2E, false, Some(",".into())));
        assert_eq!(chord_key(&azerty, Key::Char('?')).unwrap(), (0x2E, true, Some("?".into())));
        assert!(chord_key(&azerty, Key::Char('§')).is_err());
        assert_eq!(chord_key(&azerty, Key::Vk(0x70)).unwrap(), (0x7A, false, None), "F1 is where it is");
        // Not read yet: the US places.
        assert_eq!(chord_key(&[], vk(b'A')).unwrap(), (0x00, false, None));
        assert_eq!(chord_key(&[], Key::Char(',')).unwrap(), (0, false, Some(",".into())));
    }

    #[test]
    fn only_a_menus_element_is_clicked_by_showing_its_menu() {
        assert!(expands_by_menu("AXPopUpButton") && expands_by_menu("AXMenuButton"));
        assert!(!expands_by_menu("AXTextField") && !expands_by_menu("AXStaticText"));
    }

    #[test]
    fn sheets_and_dialogs_are_over_their_window_documents_are_not() {
        assert!(over_its_window("AXSheet", None));
        assert!(over_its_window("AXWindow", Some("AXDialog")));
        assert!(!over_its_window("AXWindow", Some("AXStandardWindow")));
        assert!(!over_its_window("AXWindow", None));
    }
}
