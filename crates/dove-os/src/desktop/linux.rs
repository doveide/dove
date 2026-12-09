//! The desktop on Linux, under X11 (x11rb, pure Rust): EWMH for the window
//! list and focus, `GetImage` for captures, XTest for input, the CLIPBOARD
//! selection (a thread of its own owns it while dove's text is on it), a
//! key grab for the stop key; AT-SPI over D-Bus (zbus) for elements.
//!
//! A Wayland session lets no app list, picture or drive another's
//! windows: there [`check`] fails with [`WAYLAND`] and nothing here runs.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Once, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

use x11rb::{
    CURRENT_TIME, NONE,
    connection::{Connection, RequestConnection},
    protocol::{
        Event,
        randr::ConnectionExt as _,
        shape::{ConnectionExt as _, SK},
        xproto::{
            self, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, ImageFormat, ImageOrder,
            MapState, ModMask, PropMode, SelectionNotifyEvent, SelectionRequestEvent, WindowClass,
        },
        xtest::{self, ConnectionExt as _},
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use super::{
    Controls, Image, Key, Monitor, MouseButton, Node, Patience, Rect, TopWindow, VK_CONTROL, VK_MENU, VK_META, VK_SHIFT, Window, WindowId,
};
use crate::{Error, Result};

/// Why nothing works in a Wayland session.
const WAYLAND: &str = "this is a Wayland session, and Wayland lets no app see or drive another app's windows; computer \
use needs an X11 (Xorg) session";
/// Why nothing works without an X display.
const NO_DISPLAY: &str = "there is no X display to reach (DISPLAY is unset, or the X server refused dove)";

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_CLIENT_LIST,
        _NET_CLIENT_LIST_STACKING,
        _NET_ACTIVE_WINDOW,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_ICON,
        _NET_FRAME_EXTENTS,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_MODAL,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_WINDOW_TYPE_TOOLBAR,
        _NET_WM_WINDOW_TYPE_SPLASH,
        _NET_WM_WINDOW_TYPE_MENU,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_ALLOWED_ACTIONS,
        _NET_WM_ACTION_MINIMIZE,
        _NET_WM_ACTION_MAXIMIZE_HORZ,
        UTF8_STRING,
        CLIPBOARD,
        TARGETS,
        TEXT,
        INCR,
        DOVE_CLIPBOARD,
    }
}

/// The X display dove talks to.
struct Display {
    conn: RustConnection,
    screen: usize,
    root: u32,
    atoms: Atoms,
}

fn connect() -> std::result::Result<(RustConnection, usize, Atoms), &'static str> {
    let (conn, screen) = x11rb::connect(None).map_err(|_| NO_DISPLAY)?;
    let atoms = Atoms::new(&conn).map_err(|_| NO_DISPLAY)?.reply().map_err(|_| NO_DISPLAY)?;
    Ok((conn, screen, atoms))
}

static DISPLAY: LazyLock<std::result::Result<Display, &'static str>> = LazyLock::new(|| {
    if crate::wayland() {
        return Err(WAYLAND);
    }
    let (conn, screen, atoms) = connect()?;
    let root = conn.setup().roots[screen].root;
    Ok(Display { conn, screen, root, atoms })
});

fn display() -> Result<&'static Display> {
    DISPLAY.as_ref().map_err(|reason| Error::Unsupported(reason))
}

pub(super) fn check() -> Result<()> {
    display().map(drop)
}

fn x(error: impl std::fmt::Display) -> Error {
    Error::Os(format!("X11: {error}"))
}

fn os(text: impl Into<String>) -> Error {
    Error::Os(text.into())
}

// ---- properties ----

impl Display {
    fn property(&self, window: u32, property: u32, kind: impl Into<u32>) -> Option<xproto::GetPropertyReply> {
        self.conn.get_property(false, window, property, kind, 0, u32::MAX / 4).ok()?.reply().ok().filter(|reply| reply.type_ != NONE)
    }

    fn words(&self, window: u32, property: u32, kind: impl Into<u32>) -> Vec<u32> {
        self.property(window, property, kind).and_then(|reply| reply.value32().map(Iterator::collect)).unwrap_or_default()
    }

    fn word(&self, window: u32, property: u32, kind: impl Into<u32>) -> Option<u32> {
        self.words(window, property, kind).first().copied()
    }

    fn title(&self, window: u32) -> String {
        if let Some(name) = self.property(window, self.atoms._NET_WM_NAME, self.atoms.UTF8_STRING) {
            return String::from_utf8_lossy(&name.value).into_owned();
        }
        // WM_NAME is Latin-1.
        self.property(window, AtomEnum::WM_NAME.into(), AtomEnum::ANY)
            .map(|name| name.value.iter().map(|&byte| char::from(byte)).collect())
            .unwrap_or_default()
    }

    fn pid(&self, window: u32) -> Option<u32> {
        self.word(window, self.atoms._NET_WM_PID, AtomEnum::CARDINAL)
    }

    fn states(&self, window: u32) -> Vec<u32> {
        self.words(window, self.atoms._NET_WM_STATE, AtomEnum::ATOM)
    }

    fn active(&self) -> Option<u32> {
        self.word(self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW).filter(|window| *window != NONE)
    }

    /// The managed windows, front to back.
    fn clients(&self) -> Vec<u32> {
        let mut stacking = self.words(self.root, self.atoms._NET_CLIENT_LIST_STACKING, AtomEnum::WINDOW);
        if stacking.is_empty() {
            stacking = self.words(self.root, self.atoms._NET_CLIENT_LIST, AtomEnum::WINDOW);
        }
        stacking.reverse();
        stacking
    }

    fn viewable(&self, window: u32) -> bool {
        self.conn
            .get_window_attributes(window)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|attributes| attributes.map_state == MapState::VIEWABLE)
    }

    /// The window's frame (with what the window manager draws around it),
    /// in root pixels.
    fn bounds(&self, window: u32) -> Option<Rect> {
        let geometry = self.conn.get_geometry(window).ok()?.reply().ok()?;
        let at = self.conn.translate_coordinates(window, self.root, 0, 0).ok()?.reply().ok()?;
        let extents = self.words(window, self.atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL);
        let [left, right, top, bottom] = <[u32; 4]>::try_from(extents).unwrap_or_default().map(|side| side as i32);
        Some(Rect {
            x: i32::from(at.dst_x) - left,
            y: i32::from(at.dst_y) - top,
            w: i32::from(geometry.width) + left + right,
            h: i32::from(geometry.height) + top + bottom,
        })
    }

    /// The window `window` is transient for (a dialog's main window).
    fn owner(&self, window: u32) -> Option<u32> {
        self.word(window, AtomEnum::WM_TRANSIENT_FOR.into(), AtomEnum::WINDOW).filter(|owner| *owner != NONE && *owner != window)
    }

    /// The child of the root that holds `window` (its window manager's
    /// frame, or itself).
    fn top_of(&self, mut window: u32) -> u32 {
        for _ in 0..20 {
            match self.conn.query_tree(window).ok().and_then(|cookie| cookie.reply().ok()) {
                Some(tree) if tree.parent != self.root && tree.parent != NONE => window = tree.parent,
                _ => break,
            }
        }
        window
    }
}

fn process_name(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|name| name.trim().to_owned()).unwrap_or_default()
}

pub(super) fn windows() -> Result<Vec<Window>> {
    let d = display()?;
    let me = std::process::id();
    let active = d.active();
    let mut names: HashMap<u32, String> = HashMap::new();
    Ok(d.clients()
        .into_iter()
        .map(|id| {
            let pid = d.pid(id).unwrap_or_default();
            let process = names.entry(pid).or_insert_with(|| process_name(pid)).clone();
            let hidden = d.states(id).contains(&d.atoms._NET_WM_STATE_HIDDEN);
            Window {
                id: id as isize,
                title: d.title(id),
                dove: pid == me || super::is_dove(&process),
                process,
                pid,
                bounds: d.bounds(id).unwrap_or_default(),
                visible: d.viewable(id) && !hidden,
                minimized: hidden,
                foreground: Some(id) == active,
            }
        })
        .collect())
}

pub(super) fn monitors() -> Result<Vec<Monitor>> {
    let d = display()?;
    let mut list: Vec<Monitor> = d
        .conn
        .randr_get_monitors(d.root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| {
            reply
                .monitors
                .iter()
                .map(|m| Monitor {
                    rect: Rect { x: i32::from(m.x), y: i32::from(m.y), w: i32::from(m.width), h: i32::from(m.height) },
                    primary: m.primary,
                })
                .collect()
        })
        .unwrap_or_default();
    if list.is_empty() {
        let screen = &d.conn.setup().roots[d.screen];
        list.push(Monitor {
            rect: Rect { x: 0, y: 0, w: i32::from(screen.width_in_pixels), h: i32::from(screen.height_in_pixels) },
            primary: true,
        });
    }
    if !list.iter().any(|monitor| monitor.primary) {
        list[0].primary = true;
    }
    list.sort_by_key(|monitor| (!monitor.primary, monitor.rect.x, monitor.rect.y));
    Ok(list)
}

fn window(id: WindowId) -> Option<u32> {
    u32::try_from(id).ok().filter(|id| *id != NONE)
}

pub(super) fn exists(id: WindowId) -> bool {
    let (Ok(d), Some(id)) = (display(), window(id)) else { return false };
    d.conn.get_window_attributes(id).ok().is_some_and(|cookie| cookie.reply().is_ok())
}

pub(super) fn frame(id: WindowId) -> Option<Rect> {
    let d = display().ok()?;
    let id = window(id)?;
    if !d.viewable(id) || d.states(id).contains(&d.atoms._NET_WM_STATE_HIDDEN) {
        return None;
    }
    d.bounds(id).filter(|bounds| !bounds.is_empty())
}

/// Largest icon side read.
const ICON_MAX: u32 = 64;

pub(super) fn icon(id: WindowId) -> Option<Image> {
    let d = display().ok()?;
    let words = d.words(window(id)?, d.atoms._NET_WM_ICON, AtomEnum::CARDINAL);
    // Icons one after the other: width, height, then ARGB pixels.
    let mut icons = Vec::new();
    let mut rest = words.as_slice();
    while let [w, h, pixels @ ..] = rest {
        let len = (*w as usize).checked_mul(*h as usize)?;
        if *w == 0 || *h == 0 || pixels.len() < len {
            break;
        }
        icons.push((*w, *h, &pixels[..len]));
        rest = &pixels[len..];
    }
    // The largest that fits, else the smallest, cut down to fit.
    let fitting = icons.iter().filter(|(w, h, _)| *w <= ICON_MAX && *h <= ICON_MAX).max_by_key(|(w, h, _)| w * h);
    let &(w, h, pixels) = fitting.or_else(|| icons.iter().min_by_key(|(w, h, _)| w * h))?;
    let step = w.max(h).div_ceil(ICON_MAX).max(1);
    let (width, height) = (w.div_ceil(step), h.div_ceil(step));
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let argb = pixels[((y * step) * w + x * step) as usize];
            rgba.extend_from_slice(&[(argb >> 16) as u8, (argb >> 8) as u8, argb as u8, (argb >> 24) as u8]);
        }
    }
    Some(Image { width, height, rgba })
}

// ---- focus and hits ----

/// What a click at a point lands on.
enum Hit {
    /// A managed window.
    Client(u32),
    /// A menu or a popup (override-redirect), and its process when it says.
    Popup(Option<u32>),
    Nothing,
}

fn hit(d: &Display, point: (i32, i32)) -> Hit {
    let Some(tree) = d.conn.query_tree(d.root).ok().and_then(|cookie| cookie.reply().ok()) else {
        return Hit::Nothing;
    };
    let clients = d.clients();
    let tops: Vec<(u32, u32)> = clients.iter().map(|&client| (d.top_of(client), client)).collect();
    for &child in tree.children.iter().rev() {
        let Some(attributes) = d.conn.get_window_attributes(child).ok().and_then(|cookie| cookie.reply().ok()) else {
            continue;
        };
        if attributes.map_state != MapState::VIEWABLE || attributes.class == WindowClass::INPUT_ONLY {
            continue;
        }
        let Some(geometry) = d.conn.get_geometry(child).ok().and_then(|cookie| cookie.reply().ok()) else {
            continue;
        };
        let border = i32::from(geometry.border_width) * 2;
        let area = Rect {
            x: i32::from(geometry.x),
            y: i32::from(geometry.y),
            w: i32::from(geometry.width) + border,
            h: i32::from(geometry.height) + border,
        };
        if !area.contains(point) {
            continue;
        }
        // Where its input region leaves the point out (dove's click-through
        // outline, the dock's margin), the pointer goes on to what is below.
        if let Some(input) = d.conn.shape_get_rectangles(child, SK::INPUT).ok().and_then(|cookie| cookie.reply().ok()) {
            let rects: Vec<Rect> = input
                .rectangles
                .iter()
                .map(|rect| Rect { x: i32::from(rect.x), y: i32::from(rect.y), w: i32::from(rect.width), h: i32::from(rect.height) })
                .collect();
            if !super::input_holds(area, i32::from(geometry.border_width), &rects, point) {
                continue;
            }
        }
        if let Some(&(_, client)) = tops.iter().find(|(top, _)| *top == child) {
            return Hit::Client(client);
        }
        if attributes.override_redirect {
            return Hit::Popup(d.pid(child));
        }
    }
    Hit::Nothing
}

/// `client` is `window`, or a window it owns (a dialog of it).
fn owned_by(d: &Display, client: u32, window: &Window) -> bool {
    let mut at = client;
    for _ in 0..10 {
        if at as isize == window.id {
            return true;
        }
        match d.owner(at) {
            Some(owner) => at = owner,
            None => return false,
        }
    }
    false
}

fn belongs(d: &Display, hit: &Hit, window: &Window) -> bool {
    match *hit {
        Hit::Client(client) => owned_by(d, client, window),
        Hit::Popup(Some(pid)) => pid == window.pid,
        // A menu that doesn't say whose it is: the focused window's.
        Hit::Popup(None) => d.active().is_some_and(|active| owned_by(d, active, window)),
        Hit::Nothing => false,
    }
}

pub(super) fn foreground_is(window: &Window) -> Result<()> {
    let d = display()?;
    match d.active() {
        Some(active) if owned_by(d, active, window) => Ok(()),
        Some(active) => Err(os(format!("The focus is on \"{}\", not {}", d.title(active), window.describe()))),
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
    let d = display()?;
    if foreground_is(window).is_ok() {
        return Ok(());
    }
    let id = window.id as u32;
    // As a pager asks (source 2): window managers honour that over an
    // app's own request.
    let ask = ClientMessageEvent::new(32, id, d.atoms._NET_ACTIVE_WINDOW, [2, CURRENT_TIME, 0, 0, 0]);
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    d.conn.send_event(false, d.root, mask, ask).map_err(x)?;
    d.conn.flush().map_err(x)?;
    if wait_for(Duration::from_millis(1000), || foreground_is(window).is_ok()) {
        Ok(())
    } else {
        foreground_is(window).map_err(|error| {
            os(format!(
                "The window manager didn't let me bring {} to the front. {error}. Name an `element` to click into it \
                 first, or ask the user to bring it forward.",
                window.describe()
            ))
        })
    }
}

pub(super) fn reaches(window: &Window, point: (i32, i32)) -> bool {
    display().is_ok_and(|d| belongs(d, &hit(d, point), window))
}

pub(super) fn point_on(window: &Window, point: (i32, i32)) -> Result<()> {
    let d = display()?;
    if belongs(d, &hit(d, point), window) {
        return Ok(());
    }
    let _ = focus(window);
    match hit(d, point) {
        found if belongs(d, &found, window) => Ok(()),
        Hit::Nothing => Err(os(format!(
            "That point of {} is off-screen; move the window on screen or act on an element with an action.",
            window.describe()
        ))),
        Hit::Client(other) => Err(os(format!(
            "That point is covered by \"{}\" ({}), not {}; nothing was done.",
            d.title(other),
            d.pid(other).map(process_name).unwrap_or_default(),
            window.describe()
        ))),
        Hit::Popup(pid) => Err(os(format!(
            "That point is covered by a menu of {}, not {}; nothing was done.",
            pid.map(process_name).filter(|name| !name.is_empty()).unwrap_or_else(|| "another app".into()),
            window.describe()
        ))),
    }
}

// ---- capture ----

/// How the root window's pixels are laid out: each channel's shift and
/// width in a 32-bit pixel.
fn channels(d: &Display) -> Result<[(u32, u32); 3]> {
    let screen = &d.conn.setup().roots[d.screen];
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|depth| &depth.visuals)
        .find(|visual| visual.visual_id == screen.root_visual)
        .ok_or_else(|| os("The X server didn't describe its pixels."))?;
    let channel = |mask: u32| (mask.trailing_zeros(), mask.count_ones());
    Ok([channel(visual.red_mask), channel(visual.green_mask), channel(visual.blue_mask)])
}

pub(super) fn capture_screen(area: Rect) -> Result<Image> {
    if area.is_empty() {
        return Err(os("Nothing to capture: the area is empty."));
    }
    let d = display()?;
    // The root's size now: it grows when a monitor is added.
    let root = d.conn.get_geometry(d.root).map_err(x)?.reply().map_err(x)?;
    let whole = Rect { x: 0, y: 0, w: i32::from(root.width), h: i32::from(root.height) };
    // What of the area is on the screen; the rest stays black.
    let (x0, y0) = (area.x.max(whole.x), area.y.max(whole.y));
    let (x1, y1) = ((area.x + area.w).min(whole.w), (area.y + area.h).min(whole.h));
    let mut rgba = vec![0u8; area.w as usize * area.h as usize * 4];
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    if x1 > x0 && y1 > y0 {
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let image = d
            .conn
            .get_image(ImageFormat::Z_PIXMAP, d.root, x0 as i16, y0 as i16, w as u16, h as u16, !0)
            .map_err(x)?
            .reply()
            .map_err(|_| os("Can't read the screen."))?;
        if image.data.len() < w * h * 4 {
            return Err(os("Can't read the screen: its pixels aren't 32-bit."));
        }
        let channels = channels(d)?;
        let big = d.conn.setup().image_byte_order == ImageOrder::MSB_FIRST;
        let row = image.data.len() / h;
        for y in 0..h {
            for col in 0..w {
                let at = y * row + col * 4;
                let bytes = [image.data[at], image.data[at + 1], image.data[at + 2], image.data[at + 3]];
                let pixel = if big { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) };
                let out = (((y0 - area.y) as usize + y) * area.w as usize + (x0 - area.x) as usize + col) * 4;
                for (ix, (shift, bits)) in channels.iter().enumerate() {
                    let max = (1u32 << bits) - 1;
                    rgba[out + ix] = (((pixel >> shift) & max) * 255 / max.max(1)) as u8;
                }
            }
        }
    }
    Ok(Image { width: area.w as u32, height: area.h as u32, rgba })
}

pub(super) fn capture_window(_window: &Window, area: Rect) -> Result<Image> {
    // X11 keeps no picture of a covered window (unless a compositor
    // does): the screen shows it as it is.
    capture_screen(area)
}

pub(super) fn print_window(id: WindowId) -> Option<Image> {
    capture_screen(frame(id)?).ok()
}

// ---- input ----

fn xtest(d: &Display) -> Result<()> {
    match d.conn.extension_information(xtest::X11_EXTENSION_NAME) {
        Ok(Some(_)) => Ok(()),
        _ => Err(Error::Unsupported("the X server has no XTEST extension, which input from other apps needs")),
    }
}

fn fake(d: &Display, kind: u8, detail: u8, at: (i16, i16)) -> Result<()> {
    d.conn.xtest_fake_input(kind, detail, CURRENT_TIME, d.root, at.0, at.1, 0).map_err(x)?;
    Ok(())
}

/// Send what was queued and wait until the server has done it.
fn sync(d: &Display) -> Result<()> {
    d.conn.get_input_focus().map_err(x)?.reply().map_err(x)?;
    Ok(())
}

pub(super) fn move_pointer(point: (i32, i32)) -> Result<()> {
    let d = display()?;
    xtest(d)?;
    fake(d, xproto::MOTION_NOTIFY_EVENT, 0, (point.0 as i16, point.1 as i16))?;
    sync(d)?;
    let now = d.conn.query_pointer(d.root).map_err(x)?.reply().map_err(x)?;
    if (i32::from(now.root_x) - point.0).abs() > 2 || (i32::from(now.root_y) - point.1).abs() > 2 {
        return Err(os("The X server didn't let me move the pointer (another app may hold it). Nothing was clicked."));
    }
    Ok(())
}

/// The physical button that is `logical` (1 left, 2 middle, 3 right) as
/// the user has them mapped.
fn physical(d: &Display, logical: u8) -> u8 {
    d.conn
        .get_pointer_mapping()
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .and_then(|mapping| mapping.map.iter().position(|&mapped| mapped == logical))
        .map_or(logical, |ix| ix as u8 + 1)
}

fn button_number(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
    }
}

pub(super) fn click(button: MouseButton, _nth: u32) -> Result<()> {
    let d = display()?;
    xtest(d)?;
    let number = physical(d, button_number(button));
    fake(d, xproto::BUTTON_PRESS_EVENT, number, (0, 0))?;
    fake(d, xproto::BUTTON_RELEASE_EVENT, number, (0, 0))?;
    sync(d)
}

pub(super) fn mouse_button(button: MouseButton, down: bool) -> Result<()> {
    let d = display()?;
    xtest(d)?;
    let kind = if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT };
    fake(d, kind, physical(d, button_number(button)), (0, 0))?;
    sync(d)
}

pub(super) fn scroll(horizontal: bool, forward: bool) -> Result<()> {
    let d = display()?;
    xtest(d)?;
    // Buttons 4 and 5 scroll up and down, 6 and 7 left and right.
    let number = match (horizontal, forward) {
        (false, false) => 4,
        (false, true) => 5,
        (true, false) => 6,
        (true, true) => 7,
    };
    fake(d, xproto::BUTTON_PRESS_EVENT, number, (0, 0))?;
    fake(d, xproto::BUTTON_RELEASE_EVENT, number, (0, 0))?;
    sync(d)
}

/// The keyboard mapping: keysyms by keycode.
struct Keymap {
    min: u8,
    per: usize,
    syms: Vec<u32>,
}

impl Keymap {
    fn read(d: &Display) -> Result<Self> {
        let setup = d.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let reply = d.conn.get_keyboard_mapping(min, max - min + 1).map_err(x)?.reply().map_err(x)?;
        Ok(Self { min, per: usize::from(reply.keysyms_per_keycode).max(1), syms: reply.keysyms })
    }

    /// The keycode that types `sym`, and whether with Shift.
    fn find(&self, sym: u32) -> Option<(u8, bool)> {
        self.syms.chunks(self.per).enumerate().find_map(|(ix, syms)| {
            let code = self.min.checked_add(u8::try_from(ix).ok()?)?;
            syms.iter().take(2).position(|&s| s == sym).map(|level| (code, level == 1))
        })
    }

    /// A keycode that types nothing, to map a keysym the layout lacks to.
    fn spare(&self) -> Option<u8> {
        self.syms
            .chunks(self.per)
            .enumerate()
            .rev()
            .find(|(_, syms)| syms.iter().all(|&s| s == 0))
            .and_then(|(ix, _)| self.min.checked_add(u8::try_from(ix).ok()?))
    }
}

/// The keysym of a character.
fn char_sym(c: char) -> u32 {
    let code = u32::from(c);
    if (0x20..0x7F).contains(&code) || (0xA0..=0xFF).contains(&code) { code } else { 0x0100_0000 | code }
}

const XK_SHIFT_L: u32 = 0xFFE1;

/// The keysym of a virtual-key code.
fn vk_sym(vk: u16) -> Option<u32> {
    Some(match vk {
        0x41..=0x5A => u32::from(vk) + 0x20,
        0x30..=0x39 => u32::from(vk),
        0x70..=0x87 => 0xFFBE + u32::from(vk - 0x70),
        0x0D => 0xFF0D,
        0x09 => 0xFF09,
        0x1B => 0xFF1B,
        0x20 => 0x20,
        0x08 => 0xFF08,
        0x2E => 0xFFFF,
        0x2D => 0xFF63,
        0x24 => 0xFF50,
        0x23 => 0xFF57,
        0x21 => 0xFF55,
        0x22 => 0xFF56,
        0x25 => 0xFF51,
        0x26 => 0xFF52,
        0x27 => 0xFF53,
        0x28 => 0xFF54,
        0x5D => 0xFF67,
        0x14 => 0xFFE5,
        0x90 => 0xFF7F,
        0x91 => 0xFF14,
        0x13 => 0xFF13,
        0x2C => 0xFF61,
        0xBB => 0x3D,
        0xBD => 0x2D,
        VK_SHIFT => XK_SHIFT_L,
        VK_CONTROL => 0xFFE3,
        VK_MENU => 0xFFE9,
        VK_META => 0xFFEB,
        _ => return None,
    })
}

/// Press and release `sym` with `held` keycodes down, through a spare
/// keycode when the layout has no key for it.
fn tap(d: &Display, keymap: &Keymap, sym: u32, held: &[u8]) -> Result<()> {
    let (code, shift, remapped) = match keymap.find(sym) {
        Some((code, shift)) => (code, shift, false),
        None => {
            let spare = keymap.spare().ok_or_else(|| os("The keyboard has no spare key to type that character with."))?;
            let syms = vec![sym; keymap.per];
            d.conn.change_keyboard_mapping(1, spare, keymap.per as u8, &syms).map_err(x)?;
            sync(d)?;
            // Apps read the new mapping before the key comes.
            thread::sleep(Duration::from_millis(20));
            (spare, false, true)
        }
    };
    let shift = if shift { keymap.find(XK_SHIFT_L).map(|(code, _)| code) } else { None };
    for &code in held.iter().chain(shift.iter()) {
        fake(d, xproto::KEY_PRESS_EVENT, code, (0, 0))?;
    }
    fake(d, xproto::KEY_PRESS_EVENT, code, (0, 0))?;
    fake(d, xproto::KEY_RELEASE_EVENT, code, (0, 0))?;
    for &code in held.iter().chain(shift.iter()).rev() {
        fake(d, xproto::KEY_RELEASE_EVENT, code, (0, 0))?;
    }
    sync(d)?;
    if remapped {
        thread::sleep(Duration::from_millis(20));
        d.conn.change_keyboard_mapping(1, code, keymap.per as u8, &vec![0; keymap.per]).map_err(x)?;
        sync(d)?;
    }
    Ok(())
}

pub(super) fn type_text(text: &str) -> Result<()> {
    let d = display()?;
    xtest(d)?;
    let keymap = Keymap::read(d)?;
    for c in text.chars() {
        let sym = match c {
            '\n' | '\r' => 0xFF0D,
            '\t' => 0xFF09,
            c => char_sym(c),
        };
        tap(d, &keymap, sym, &[])?;
    }
    Ok(())
}

pub(super) fn press(mods: &[u16], key: Key) -> Result<()> {
    let d = display()?;
    xtest(d)?;
    let keymap = Keymap::read(d)?;
    let held: Vec<u8> = mods.iter().filter_map(|&m| keymap.find(vk_sym(m)?)).map(|(code, _)| code).collect();
    let sym = match key {
        Key::Vk(vk) => vk_sym(vk).ok_or_else(|| os(format!("Key 0x{vk:02X} has no key on this keyboard.")))?,
        Key::Char(c) => char_sym(c),
    };
    tap(d, &keymap, sym, &held)
}

// ---- clipboard ----

/// The clipboard's text while dove owns it, and the window that owns it,
/// on a connection a thread of its own serves.
struct Owner {
    conn: RustConnection,
    window: u32,
    atoms: Atoms,
    text: Mutex<Option<String>>,
}

static OWNER: LazyLock<Option<Arc<Owner>>> = LazyLock::new(|| {
    let (conn, screen, atoms) = connect().ok()?;
    let root = conn.setup().roots[screen].root;
    let window = hidden_window(&conn, root).ok()?;
    let owner = Arc::new(Owner { conn, window, atoms, text: Mutex::new(None) });
    let serving = owner.clone();
    thread::Builder::new().name("dove-clipboard".into()).spawn(move || serve(&serving)).ok()?;
    Some(owner)
});

fn hidden_window(conn: &RustConnection, root: u32) -> std::result::Result<u32, Box<dyn std::error::Error>> {
    let window = conn.generate_id()?;
    let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.create_window(0, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, 0, &aux)?;
    conn.flush()?;
    Ok(window)
}

/// Answer other apps' requests for the text dove put on the clipboard.
fn serve(owner: &Owner) {
    while let Ok(event) = owner.conn.wait_for_event() {
        match event {
            Event::SelectionRequest(request) => answer(owner, &request),
            Event::SelectionClear(_) => *owner.text.lock().unwrap_or_else(PoisonError::into_inner) = None,
            _ => {}
        }
    }
}

fn answer(owner: &Owner, request: &SelectionRequestEvent) {
    let atoms = &owner.atoms;
    // Old clients name no property: the target is it.
    let property = if request.property == NONE { request.target } else { request.property };
    let text = owner.text.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let limit = owner.conn.maximum_request_bytes().saturating_sub(1024);
    let given = match text {
        Some(_) if request.target == atoms.TARGETS => owner
            .conn
            .change_property32(
                PropMode::REPLACE,
                request.requestor,
                property,
                AtomEnum::ATOM,
                &[atoms.TARGETS, atoms.UTF8_STRING, atoms.TEXT, AtomEnum::STRING.into()],
            )
            .is_ok(),
        Some(text) if [atoms.UTF8_STRING, atoms.TEXT, AtomEnum::STRING.into()].contains(&request.target) && text.len() < limit => {
            let kind = if request.target == atoms.TEXT { atoms.UTF8_STRING } else { request.target };
            owner.conn.change_property8(PropMode::REPLACE, request.requestor, property, kind, text.as_bytes()).is_ok()
        }
        _ => false,
    };
    let notify = SelectionNotifyEvent {
        response_type: xproto::SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: request.time,
        requestor: request.requestor,
        selection: request.selection,
        target: request.target,
        property: if given { property } else { NONE },
    };
    let _ = owner.conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify);
    let _ = owner.conn.flush();
}

/// How long a clipboard read waits for the app that owns it.
const CLIPBOARD_WAIT: Duration = Duration::from_secs(2);

pub(super) fn clipboard_text() -> Result<Option<String>> {
    let d = display()?;
    let owner = d.conn.get_selection_owner(d.atoms.CLIPBOARD).map_err(x)?.reply().map_err(x)?.owner;
    if owner == NONE {
        return Ok(None);
    }
    if let Some(ours) = OWNER.as_ref().filter(|ours| ours.window == owner) {
        return Ok(ours.text.lock().unwrap_or_else(PoisonError::into_inner).clone());
    }
    // A connection of this read's own, whose events are its alone.
    let (conn, screen, atoms) = connect().map_err(Error::Unsupported)?;
    let window = hidden_window(&conn, conn.setup().roots[screen].root).map_err(x)?;
    conn.convert_selection(window, atoms.CLIPBOARD, atoms.UTF8_STRING, atoms.DOVE_CLIPBOARD, CURRENT_TIME).map_err(x)?;
    conn.flush().map_err(x)?;
    let until = Instant::now() + CLIPBOARD_WAIT;
    let next = |conn: &RustConnection| -> Result<Option<Event>> {
        loop {
            if let Some(event) = conn.poll_for_event().map_err(x)? {
                return Ok(Some(event));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(5));
        }
    };
    let notified = loop {
        match next(&conn)? {
            Some(Event::SelectionNotify(notify)) => break notify,
            Some(_) => continue,
            None => return Err(os("The app that holds the clipboard didn't answer; try again.")),
        }
    };
    if notified.property == NONE {
        return Ok(None);
    }
    let read = |conn: &RustConnection| -> Result<xproto::GetPropertyReply> {
        conn.get_property(true, window, atoms.DOVE_CLIPBOARD, AtomEnum::ANY, 0, u32::MAX / 4).map_err(x)?.reply().map_err(x)
    };
    let first = read(&conn)?;
    let mut bytes = first.value;
    if first.type_ == atoms.INCR {
        // Large text comes in pieces, each one announced by the property
        // being set again; an empty piece ends it.
        bytes = Vec::new();
        loop {
            match next(&conn)? {
                Some(Event::PropertyNotify(change))
                    if change.atom == atoms.DOVE_CLIPBOARD && change.state == xproto::Property::NEW_VALUE =>
                {
                    let piece = read(&conn)?;
                    if piece.value.is_empty() {
                        break;
                    }
                    bytes.extend_from_slice(&piece.value);
                }
                Some(_) => continue,
                None => return Err(os("The app that holds the clipboard stopped sending it; try again.")),
            }
        }
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

pub(super) fn set_clipboard_text(text: &str) -> Result<()> {
    display()?;
    let owner = OWNER.as_ref().ok_or_else(|| os("Can't take the clipboard."))?;
    *owner.text.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
    owner.conn.set_selection_owner(owner.window, owner.atoms.CLIPBOARD, CURRENT_TIME).map_err(x)?;
    let now = owner.conn.get_selection_owner(owner.atoms.CLIPBOARD).map_err(x)?.reply().map_err(x)?.owner;
    if now != owner.window {
        return Err(os("Another app kept the clipboard; try again."));
    }
    Ok(())
}

// ---- another program's dialogs ----

pub(super) fn top_windows(pids: &[u32]) -> Vec<TopWindow> {
    let Ok(d) = display() else { return Vec::new() };
    let a = &d.atoms;
    let kinds = [
        (a._NET_WM_WINDOW_TYPE_DIALOG, "dialog"),
        (a._NET_WM_WINDOW_TYPE_NORMAL, "normal"),
        (a._NET_WM_WINDOW_TYPE_UTILITY, "utility"),
        (a._NET_WM_WINDOW_TYPE_TOOLBAR, "toolbar"),
        (a._NET_WM_WINDOW_TYPE_SPLASH, "splash"),
        (a._NET_WM_WINDOW_TYPE_MENU, "menu"),
        (a._NET_WM_WINDOW_TYPE_DOCK, "dock"),
        (a._NET_WM_WINDOW_TYPE_DESKTOP, "desktop"),
        (a._NET_WM_WINDOW_TYPE_NOTIFICATION, "notification"),
    ];
    d.clients()
        .into_iter()
        .filter_map(|id| {
            let pid = d.pid(id)?;
            pids.binary_search(&pid).ok()?;
            let owner = d.owner(id);
            let types = d.words(id, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM);
            // Without a type, a window that belongs to another is a dialog.
            let class = types
                .iter()
                .find_map(|kind| kinds.iter().find(|(atom, _)| atom == kind).map(|(_, name)| *name))
                .unwrap_or(if owner.is_some() { "dialog" } else { "normal" });
            let states = d.states(id);
            let actions = d.words(id, a._NET_WM_ALLOWED_ACTIONS, AtomEnum::ATOM);
            let sizes = if actions.is_empty() {
                class == "normal"
            } else {
                actions.contains(&a._NET_WM_ACTION_MINIMIZE) || actions.contains(&a._NET_WM_ACTION_MAXIMIZE_HORZ)
            };
            let hidden = states.contains(&a._NET_WM_STATE_HIDDEN);
            Some(TopWindow {
                id: id as isize,
                pid,
                class: class.to_owned(),
                title: d.title(id),
                shown: d.viewable(id) && !hidden && d.bounds(id).is_some_and(|bounds| !bounds.is_empty()),
                caption: matches!(class, "normal" | "dialog"),
                sizes,
                tool: matches!(class, "utility" | "toolbar"),
                owned: owner.is_some(),
                modal: states.contains(&a._NET_WM_STATE_MODAL),
            })
        })
        .collect()
}

pub(super) fn is_open(id: WindowId) -> bool {
    let (Ok(d), Some(id)) = (display(), window(id)) else { return false };
    d.viewable(id) && !d.states(id).contains(&d.atoms._NET_WM_STATE_HIDDEN)
}

pub(super) fn controls(id: WindowId, _until: Instant) -> Option<Controls> {
    // An X11 window's parts are all in its AT-SPI tree, whose reads have a
    // deadline of their own.
    exists(id).then(Controls::default)
}

pub(super) fn outranks(_pid: u32) -> bool {
    // X11 has no integrity levels: every client's windows are listed,
    // pictured and driven alike.
    false
}

// ---- the stop key ----
//
// A grab of Esc on the root window, on a connection of its own whose
// thread waits for the key.

struct Grab {
    conn: RustConnection,
    root: u32,
    escape: u8,
}

static GRAB: OnceLock<Option<Arc<Grab>>> = OnceLock::new();

fn start_grab() -> Option<Arc<Grab>> {
    let d = display().ok()?;
    let (conn, screen, _) = connect().ok()?;
    let root = conn.setup().roots[screen].root;
    let escape = Keymap::read(d).ok()?.find(0xFF1B)?.0;
    let grab = Arc::new(Grab { conn, root, escape });
    let waiting = grab.clone();
    let spawned = thread::Builder::new().name("dove-esc-grab".into()).spawn(move || {
        while let Ok(event) = waiting.conn.wait_for_event() {
            if let Event::KeyPress(key) = event
                && key.detail == waiting.escape
            {
                super::stop_key_pressed();
            }
        }
    });
    if let Err(error) = spawned {
        log::warn!("can't start the Esc grab thread: {error}");
        return None;
    }
    Some(grab)
}

/// The lock modifiers a grab has to cover: none, Caps Lock, Num Lock, both.
fn locks() -> [ModMask; 4] {
    [ModMask::from(0u16), ModMask::LOCK, ModMask::M2, ModMask::LOCK | ModMask::M2]
}

pub(super) fn hold_stop_key(hold: bool) {
    if !hold && GRAB.get().is_none() {
        return;
    }
    let Some(grab) = GRAB.get_or_init(start_grab) else { return };
    for modifiers in locks() {
        let done = if hold {
            grab.conn
                .grab_key(false, grab.root, modifiers, grab.escape, GrabMode::ASYNC, GrabMode::ASYNC)
                .map_err(x)
                .and_then(|cookie| cookie.check().map_err(x))
        } else {
            grab.conn.ungrab_key(grab.escape, grab.root, modifiers).map_err(x).and_then(|cookie| cookie.check().map_err(x))
        };
        if let Err(error) = done {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| log::warn!("Esc can't stop input driving: another app holds Esc ({error})"));
        }
    }
}

// ---- AT-SPI ----

/// An accessible object of another app: its bus name and object path.
#[derive(Clone)]
pub(super) struct Element {
    bus: String,
    path: OwnedObjectPath,
}

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const ACTION: &str = "org.a11y.atspi.Action";
const TEXT: &str = "org.a11y.atspi.Text";
const NULL_PATH: &str = "/org/a11y/atspi/null";

/// AT-SPI state bits.
const STATE_CHECKED: u32 = 4;
const STATE_EDITABLE: u32 = 7;
const STATE_ENABLED: u32 = 8;
const STATE_FOCUSABLE: u32 = 11;
const STATE_FOCUSED: u32 = 12;
const STATE_SENSITIVE: u32 = 24;
const STATE_SHOWING: u32 = 25;
/// AT-SPI roles dove asks about.
const ROLE_PASSWORD_TEXT: u32 = 40;

/// The accessibility bus, with how long a call waits for an app.
fn atspi(patience: Patience) -> Result<&'static zbus::blocking::Connection> {
    fn open(timeout: Duration) -> std::result::Result<zbus::blocking::Connection, String> {
        let session = zbus::blocking::Connection::session().map_err(|error| error.to_string())?;
        let reply = session
            .call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.a11y.Bus"), "GetAddress", &())
            .map_err(|error| error.to_string())?;
        let address: String = reply.body().deserialize().map_err(|error| error.to_string())?;
        zbus::blocking::connection::Builder::address(address.as_str())
            .map_err(|error| error.to_string())?
            .method_timeout(timeout)
            .build()
            .map_err(|error| error.to_string())
    }
    static DRIVING: LazyLock<std::result::Result<zbus::blocking::Connection, String>> = LazyLock::new(|| open(Duration::from_secs(5)));
    static GLANCE: LazyLock<std::result::Result<zbus::blocking::Connection, String>> = LazyLock::new(|| open(Duration::from_millis(500)));
    let bus = match patience {
        Patience::Driving => &*DRIVING,
        Patience::Glance => &*GLANCE,
    };
    bus.as_ref().map_err(|error| os(format!("AT-SPI (the accessibility bus) isn't reachable: {error}")))
}

impl Element {
    fn call<B, R>(&self, bus: &zbus::blocking::Connection, iface: &str, method: &str, body: &B) -> Option<R>
    where
        B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> zbus::export::serde::Deserialize<'d> + zbus::zvariant::Type,
    {
        let reply = bus.call_method(Some(self.bus.as_str()), self.path.as_str(), Some(iface), method, body).ok()?;
        reply.body().deserialize().ok()
    }

    fn property(&self, bus: &zbus::blocking::Connection, iface: &str, name: &str) -> Option<OwnedValue> {
        self.call(bus, "org.freedesktop.DBus.Properties", "Get", &(iface, name))
    }

    fn of((bus, path): (String, OwnedObjectPath)) -> Option<Self> {
        (path.as_str() != NULL_PATH && !bus.is_empty()).then_some(Self { bus, path })
    }

    fn children_on(&self, bus: &zbus::blocking::Connection) -> Vec<Element> {
        self.call::<_, Vec<(String, OwnedObjectPath)>>(bus, ACCESSIBLE, "GetChildren", &())
            .unwrap_or_default()
            .into_iter()
            .filter_map(Self::of)
            .collect()
    }

    fn raw_role(&self, bus: &zbus::blocking::Connection) -> u32 {
        self.call(bus, ACCESSIBLE, "GetRole", &()).unwrap_or_default()
    }

    fn states(&self, bus: &zbus::blocking::Connection) -> u64 {
        let words: Vec<u32> = self.call(bus, ACCESSIBLE, "GetState", &()).unwrap_or_default();
        words.iter().take(2).enumerate().fold(0, |bits, (ix, word)| bits | u64::from(*word) << (32 * ix))
    }

    fn name_on(&self, bus: &zbus::blocking::Connection) -> String {
        self.property(bus, ACCESSIBLE, "Name").and_then(|value| String::try_from(value).ok()).unwrap_or_default()
    }

    fn extents(&self, bus: &zbus::blocking::Connection) -> Option<Rect> {
        let (x, y, w, h): (i32, i32, i32, i32) = self.call(bus, COMPONENT, "GetExtents", &(0u32,))?;
        Some(Rect { x, y, w, h })
    }

    fn text(&self, bus: &zbus::blocking::Connection) -> Option<String> {
        self.call::<_, String>(bus, TEXT, "GetText", &(0i32, -1i32)).filter(|text| !text.is_empty())
    }

    /// The process of the app this element is in.
    fn pid(&self, bus: &zbus::blocking::Connection) -> Option<u32> {
        let reply = bus
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixProcessID",
                &(self.bus.as_str(),),
            )
            .ok()?;
        reply.body().deserialize().ok()
    }

    pub(super) fn bounds(&self) -> Result<Rect> {
        let bus = atspi(Patience::Driving)?;
        self.extents(bus).ok_or_else(|| os("AT-SPI couldn't read the element: it is gone."))
    }

    pub(super) fn role(&self) -> &'static str {
        let Ok(bus) = atspi(Patience::Driving) else { return "Element" };
        role_name(self.raw_role(bus), self.states(bus))
    }

    pub(super) fn name(&self) -> String {
        atspi(Patience::Driving).map(|bus| self.name_on(bus)).unwrap_or_default()
    }

    pub(super) fn is_password(&self) -> bool {
        atspi(Patience::Driving).is_ok_and(|bus| self.raw_role(bus) == ROLE_PASSWORD_TEXT)
    }

    pub(super) fn focus(&self) -> Result<()> {
        let bus = atspi(Patience::Driving)?;
        match self.call::<_, bool>(bus, COMPONENT, "GrabFocus", &()) {
            Some(true) => Ok(()),
            _ => Err(os("AT-SPI couldn't focus the element.")),
        }
    }

    /// Press it through its first action that clicks (no pointer).
    pub(super) fn press(&self) -> Option<&'static str> {
        let bus = atspi(Patience::Driving).ok()?;
        let count = self.property(bus, ACTION, "NActions").and_then(|value| i32::try_from(value).ok()).unwrap_or_default();
        let names: Vec<String> = (0..count).map(|ix| self.call(bus, ACTION, "GetName", &(ix,)).unwrap_or_default()).collect();
        const PRESSES: [&str; 6] = ["click", "press", "activate", "toggle", "jump", "select"];
        let ix = PRESSES.iter().find_map(|wanted| names.iter().position(|name| name.eq_ignore_ascii_case(wanted)))?;
        let done: bool = self.call(bus, ACTION, "DoAction", &(ix as i32,))?;
        done.then(|| match (names[ix].to_ascii_lowercase().as_str(), self.role()) {
            ("toggle", _) | (_, "CheckBox") => "Toggled",
            ("select", _) => "Selected",
            _ => "Invoked",
        })
    }

    pub(super) fn click_point(&self) -> Option<(i32, i32)> {
        self.bounds().ok().filter(|bounds| !bounds.is_empty()).map(|bounds| bounds.center())
    }
}

/// UI Automation's name for an AT-SPI role.
fn role_name(role: u32, states: u64) -> &'static str {
    let editable = states & (1 << STATE_EDITABLE) != 0;
    match role {
        2 | 16 | 23 | 28 | 69 | 75 | 101 => "Window",
        5 => "Calendar",
        7 => "CheckBox",
        8 | 35 | 45 | 59 => "MenuItem",
        10 | 47 | 57 | 58 => "HeaderItem",
        11 => "ComboBox",
        12 | 40 | 79 | 77 => "Edit",
        61 if editable => "Edit",
        29 | 61 | 73 | 81 | 83 | 116 => "Text",
        26 | 27 => "Image",
        31 | 98 => "List",
        32 => "ListItem",
        33 | 41 => "Menu",
        34 => "MenuBar",
        37 => "TabItem",
        38 => "Tab",
        42 | 103 => "ProgressBar",
        43 | 62 => "Button",
        44 => "RadioButton",
        48 => "ScrollBar",
        50 => "Separator",
        51 => "Slider",
        52 => "Spinner",
        54 => "StatusBar",
        55 => "Table",
        56 | 90 => "DataItem",
        60 | 82 | 92..=96 => "Document",
        63 => "ToolBar",
        64 => "ToolTip",
        65 | 66 => "Tree",
        88 => "Hyperlink",
        91 => "TreeItem",
        104 => "TitleBar",
        17 | 19 | 24 | 30 | 36 | 39 | 46 | 49 | 53 | 68 | 84 => "Pane",
        20 | 71 | 72 | 85 | 87 | 99 => "Group",
        _ => "Element",
    }
}

/// Elements read of one tree at most: AT-SPI asks the app once for each
/// fact.
const MAX_NODES: usize = 5000;
/// Levels read of one tree at most.
const MAX_DEPTH: usize = 60;

fn node(bus: &zbus::blocking::Connection, element: &Element, budget: &mut usize, texts: &mut usize, depth: usize) -> Node {
    *budget = budget.saturating_sub(1);
    let (raw_role, states) = (element.raw_role(bus), element.states(bus));
    let role = role_name(raw_role, states);
    let has = |bit: u32| states & (1 << bit) != 0;
    let password = raw_role == ROLE_PASSWORD_TEXT;
    let value = if !password && matches!(role, "Edit" | "Document") && *texts > 0 {
        *texts -= 1;
        element.text(bus)
    } else {
        None
    };
    let mut children = Vec::new();
    if depth < MAX_DEPTH {
        for child in element.children_on(bus) {
            if *budget == 0 {
                break;
            }
            // What isn't on screen (a closed menu's items) is left out.
            if child.states(bus) & (1 << STATE_SHOWING) == 0 {
                continue;
            }
            children.push(node(bus, &child, budget, texts, depth + 1));
        }
    }
    Node {
        role,
        name: element.name_on(bus),
        value,
        rect: element.extents(bus).unwrap_or_default(),
        focused: has(STATE_FOCUSED),
        enabled: has(STATE_ENABLED) || has(STATE_SENSITIVE),
        password,
        toggled: matches!(raw_role, 7 | 62).then(|| has(STATE_CHECKED)),
        focusable: has(STATE_FOCUSABLE),
        children,
        element: super::Element(element.clone()),
    }
}

/// The AT-SPI frame of X window `id`: among the windows of the app of its
/// process, the one with its title, else its bounds, else the only one.
fn frame_of(bus: &zbus::blocking::Connection, id: u32) -> Result<Element> {
    let d = display()?;
    let pid = d.pid(id).ok_or_else(|| os("The window doesn't say its process, so AT-SPI can't find it."))?;
    let registry =
        Element { bus: "org.a11y.atspi.Registry".into(), path: OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root").map_err(x)? };
    let app = registry
        .children_on(bus)
        .into_iter()
        .find(|app| app.pid(bus) == Some(pid))
        .ok_or_else(|| os("The window's app doesn't take part in AT-SPI (its accessibility is off, or it has none)."))?;
    let frames = app.children_on(bus);
    let title = d.title(id);
    let bounds = d.bounds(id);
    if let Some(frame) = frames.iter().find(|frame| !title.is_empty() && frame.name_on(bus) == title) {
        return Ok(frame.clone());
    }
    if let Some(frame) =
        frames.iter().find(|frame| frame.extents(bus).zip(bounds).is_some_and(|(theirs, ours)| ours.contains(theirs.center())))
    {
        return Ok(frame.clone());
    }
    match frames.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(os("AT-SPI couldn't tell which of its app's windows this is.")),
    }
}

pub(super) fn ui_tree(id: WindowId, patience: Patience) -> Result<Node> {
    let bus = atspi(patience)?;
    let id = window(id).ok_or_else(|| os("No such window."))?;
    let frame = frame_of(bus, id)?;
    let (mut budget, mut texts) = (MAX_NODES, 50);
    Ok(node(bus, &frame, &mut budget, &mut texts, 0))
}

pub(super) fn element_tree(element: &Element) -> Result<Node> {
    let bus = atspi(Patience::Driving)?;
    let (mut budget, mut texts) = (MAX_NODES, 50);
    Ok(node(bus, element, &mut budget, &mut texts, 0))
}

pub(super) fn element_at(point: (i32, i32)) -> Option<Element> {
    let d = display().ok()?;
    let Hit::Client(client) = hit(d, point) else { return None };
    let bus = atspi(Patience::Driving).ok()?;
    let mut at = frame_of(bus, client).ok()?;
    for _ in 0..MAX_DEPTH {
        let deeper = at
            .call::<_, (String, OwnedObjectPath)>(bus, COMPONENT, "GetAccessibleAtPoint", &(point.0, point.1, 0u32))
            .and_then(Element::of);
        match deeper {
            Some(next) if next.path != at.path || next.bus != at.bus => at = next,
            _ => break,
        }
    }
    Some(at)
}

pub(super) fn focused_element() -> Option<Element> {
    let d = display().ok()?;
    let bus = atspi(Patience::Driving).ok()?;
    let frame = frame_of(bus, d.active()?).ok()?;
    // Breadth first through what is on screen, for the one focused.
    let mut queue = std::collections::VecDeque::from([frame]);
    let mut budget = 3000usize;
    while let Some(element) = queue.pop_front() {
        let states = element.states(bus);
        if states & (1 << STATE_FOCUSED) != 0 {
            return Some(element);
        }
        budget = budget.checked_sub(1)?;
        queue.extend(element.children_on(bus));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_and_keys_have_keysyms() {
        assert_eq!(char_sym('a'), 0x61);
        assert_eq!(char_sym('é'), 0xE9);
        assert_eq!(char_sym('€'), 0x0100_20AC);
        assert_eq!(vk_sym(b'S' as u16), Some(0x73));
        assert_eq!(vk_sym(0x70), Some(0xFFBE), "F1");
        assert_eq!(vk_sym(VK_CONTROL), Some(0xFFE3));
        assert_eq!(vk_sym(0x07), None);
    }

    #[test]
    fn keymaps_find_keys_and_spares() {
        let keymap = Keymap { min: 8, per: 2, syms: vec![0x61, 0x41, 0, 0, 0x31, 0x21] };
        assert_eq!(keymap.find(0x61), Some((8, false)));
        assert_eq!(keymap.find(0x21), Some((10, true)));
        assert_eq!(keymap.find(0x62), None);
        assert_eq!(keymap.spare(), Some(9));
    }

    #[test]
    fn roles_read_as_ui_automation_names_them() {
        assert_eq!(role_name(43, 0), "Button");
        assert_eq!(role_name(61, 1 << STATE_EDITABLE), "Edit");
        assert_eq!(role_name(61, 0), "Text");
        assert_eq!(role_name(23, 0), "Window");
        assert_eq!(role_name(999, 0), "Element");
    }
}
