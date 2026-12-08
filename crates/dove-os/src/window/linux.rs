//! X11 through x11rb's pure-Rust connection: EWMH for stacking and the
//! active window, the SHAPE extension's input region, RandR monitors,
//! `GetImage` captures. Desktop units are physical pixels. Under Wayland
//! (GPUI's choice whenever `WAYLAND_DISPLAY` is set) every call is
//! [`WAYLAND`].

use std::{fmt::Display, sync::LazyLock};

use x11rb::{
    connection::Connection as _,
    properties::WmHints,
    protocol::{
        randr::ConnectionExt as _,
        shape::{ConnectionExt as _, SK, SO},
        xproto::{
            Atom, AtomEnum, ClientMessageEvent, ClipOrdering, ConfigureWindowAux, ConnectionExt as _, EventMask,
            ImageFormat, MapState, PropMode, Rectangle, StackMode, Window,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use super::{Handle, Icons, Image, Info, Monitor, Op, Rect, Shape, Through, WAYLAND, WindowId, rectangles};
use crate::{Error, Result};

/// `_NET_WM_STATE` actions.
const REMOVE: u32 = 0;
const ADD: u32 = 1;

struct X11 {
    conn: RustConnection,
    root: Window,
}

/// This process's connection to the X server, made on first use.
static CONNECTION: LazyLock<Option<X11>> = LazyLock::new(|| {
    if wayland() {
        return None;
    }
    match x11rb::connect(None) {
        Ok((conn, screen)) => {
            let root = conn.setup().roots.get(screen)?.root;
            Some(X11 { conn, root })
        },
        Err(error) => {
            log::warn!("window: no X server: {error}");
            None
        },
    }
});

fn x11() -> Result<&'static X11> {
    CONNECTION.as_ref().ok_or(if wayland() { WAYLAND } else { Error::Unsupported("no X server (DISPLAY)") })
}

/// A Wayland session, where GPUI opens Wayland windows.
fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty())
}

fn os(error: impl Display) -> Error {
    Error::Os(format!("X11: {error}"))
}

pub fn supported(op: Op) -> bool {
    op != Op::IconTheme && x11().is_ok()
}

fn window(handle: Handle) -> Result<Window> {
    match handle {
        Handle::Xlib(xlib) => Ok(xlib.window as Window),
        Handle::Xcb(xcb) => Ok(xcb.window.get()),
        Handle::Wayland(_) => Err(WAYLAND),
        _ => Err(Error::Unsupported("a window that isn't an X11 window")),
    }
}

fn atom(x: &X11, name: &str) -> Result<Atom> {
    Ok(x.conn.intern_atom(false, name.as_bytes()).map_err(os)?.reply().map_err(os)?.atom)
}

fn flush(x: &X11) -> Result<()> {
    x.conn.flush().map_err(os)
}

pub fn id(handle: Handle) -> Option<WindowId> {
    window(handle).ok().map(|window| WindowId(window as isize))
}

/// GPUI's pop-ups are override-redirect: no frame, no window manager.
fn override_redirect(x: &X11, window: Window) -> Result<bool> {
    Ok(x.conn.get_window_attributes(window).map_err(os)?.reply().map_err(os)?.override_redirect)
}

pub fn set_rect(handle: Handle, rect: Rect) -> Result<()> {
    let (x, window) = (x11()?, window(handle)?);
    let aux = ConfigureWindowAux::new()
        .x(rect.x.round() as i32)
        .y(rect.y.round() as i32)
        .width(rect.w.round().max(1.) as u32)
        .height(rect.h.round().max(1.) as u32);
    x.conn.configure_window(window, &aux).map_err(os)?;
    flush(x)
}

pub fn set_region(handle: Handle, shapes: &[Shape]) -> Result<()> {
    let (x, window) = (x11()?, window(handle)?);
    let clamp16 = |value: i32| value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let rects: Vec<Rectangle> = rectangles(shapes)
        .into_iter()
        .map(|(left, top, width, height)| Rectangle {
            x: clamp16(left),
            y: clamp16(top),
            width: width.min(u32::from(u16::MAX)) as u16,
            height: height.min(u32::from(u16::MAX)) as u16,
        })
        .collect();
    x.conn
        .shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, window, 0, 0, &rects)
        .map_err(os)?;
    flush(x)
}

/// A managed window asks the window manager (`_NET_WM_STATE_ABOVE`); an
/// override-redirect one is raised itself (no manager stacks it lower).
pub fn set_topmost(handle: Handle, topmost: bool) -> Result<()> {
    let (x, window) = (x11()?, window(handle)?);
    if override_redirect(x, window)? {
        if topmost {
            x.conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).map_err(os)?;
        }
        return flush(x);
    }
    let (state, above) = (atom(x, "_NET_WM_STATE")?, atom(x, "_NET_WM_STATE_ABOVE")?);
    let event = ClientMessageEvent::new(32, window, state, [if topmost { ADD } else { REMOVE }, above, 0, 1, 0]);
    x.conn
        .send_event(false, x.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event)
        .map_err(os)?;
    flush(x)
}

/// Mapped with a user time of 0, which asks the window manager not to
/// focus it.
pub fn show(handle: Handle, visible: bool) -> Result<()> {
    let (x, window) = (x11()?, window(handle)?);
    if visible {
        let time = atom(x, "_NET_WM_USER_TIME")?;
        x.conn.change_property32(PropMode::REPLACE, window, time, AtomEnum::CARDINAL, &[0]).map_err(os)?;
        x.conn.map_window(window).map_err(os)?;
    } else {
        x.conn.unmap_window(window).map_err(os)?;
    }
    flush(x)
}

/// `WM_HINTS`' input field: whether the window manager gives the window the
/// keyboard focus.
fn set_input_hint(handle: Handle, input: bool) -> Result<()> {
    let (x, window) = (x11()?, window(handle)?);
    let mut hints = WmHints::get(&x.conn, window).map_err(os)?.reply().map_err(os)?.unwrap_or_default();
    hints.input = Some(input);
    hints.set(&x.conn, window).map_err(os)?;
    flush(x)
}

pub fn never_activate(handle: Handle) -> Result<()> {
    set_input_hint(handle, false)
}

pub fn click_activates(handle: Handle, activates: bool) -> Result<()> {
    set_input_hint(handle, activates)
}

/// An empty input region: the server passes the pointer to whatever is
/// under the window, in any app.
pub fn click_through(handle: Handle, _through: Through) -> Result<()> {
    set_region(handle, &[])?;
    set_input_hint(handle, false)
}

/// X11 draws nothing behind a transparent window.
pub fn clear_backdrop(handle: Handle) -> Result<()> {
    window(handle).and(x11()).map(drop)
}

/// Desktop units (pixels) per logical pixel: `Xft.dpi` / 96, as GPUI reads it.
fn scale(x: &X11) -> f32 {
    x11rb::resource_manager::new_from_default(&x.conn)
        .ok()
        .and_then(|db| db.get_value::<f32>("Xft.dpi", "").ok().flatten())
        .filter(|dpi| *dpi > 0.)
        .map_or(1., |dpi| dpi / 96.)
}

/// The work area of the current desktop (`_NET_WORKAREA`).
fn work_area(x: &X11) -> Option<Rect> {
    let current = atom(x, "_NET_CURRENT_DESKTOP").ok()?;
    let desktop = x
        .conn
        .get_property(false, x.root, current, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()
        .and_then(|reply| reply.value32()?.next())
        .unwrap_or(0) as usize;
    let workarea = atom(x, "_NET_WORKAREA").ok()?;
    let reply = x.conn.get_property(false, x.root, workarea, AtomEnum::CARDINAL, 0, 4096).ok()?.reply().ok()?;
    let values: Vec<u32> = reply.value32()?.collect();
    let area = values.get(desktop * 4..desktop * 4 + 4).or_else(|| values.get(..4))?;
    Some(Rect::new(area[0] as f32, area[1] as f32, area[2] as f32, area[3] as f32))
}

pub fn monitors() -> Result<Vec<Monitor>> {
    let x = x11()?;
    let reply = x.conn.randr_get_monitors(x.root, true).map_err(os)?.reply().map_err(os)?;
    let (scale, work) = (scale(x), work_area(x));
    let monitors = reply
        .monitors
        .iter()
        .map(|monitor| {
            let bounds =
                Rect::new(f32::from(monitor.x), f32::from(monitor.y), f32::from(monitor.width), f32::from(monitor.height));
            let id = x
                .conn
                .get_atom_name(monitor.name)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map_or_else(|| monitor.name.to_string(), |reply| String::from_utf8_lossy(&reply.name).into_owned());
            Monitor {
                id,
                bounds,
                // The desktop's work area spans every monitor: this one's share.
                work: work.and_then(|work| work.intersect(&bounds)).unwrap_or(bounds),
                scale,
                primary: monitor.primary,
            }
        })
        .collect();
    Ok(monitors)
}

pub fn cursor() -> Result<(f32, f32)> {
    let x = x11()?;
    let pointer = x.conn.query_pointer(x.root).map_err(os)?.reply().map_err(os)?;
    Ok((f32::from(pointer.root_x), f32::from(pointer.root_y)))
}

/// The active window (`_NET_ACTIVE_WINDOW`) is another app's and full screen.
pub fn fullscreen_app() -> Result<bool> {
    let x = x11()?;
    let active = atom(x, "_NET_ACTIVE_WINDOW")?;
    let Some(window) = x
        .conn
        .get_property(false, x.root, active, AtomEnum::WINDOW, 0, 1)
        .map_err(os)?
        .reply()
        .map_err(os)?
        .value32()
        .and_then(|mut values| values.next())
        .filter(|window| *window != 0)
    else {
        return Ok(false);
    };
    let pid = atom(x, "_NET_WM_PID")?;
    let owner = x
        .conn
        .get_property(false, window, pid, AtomEnum::CARDINAL, 0, 1)
        .map_err(os)?
        .reply()
        .map_err(os)?
        .value32()
        .and_then(|mut values| values.next());
    if owner == Some(std::process::id()) {
        return Ok(false);
    }
    let (state, fullscreen) = (atom(x, "_NET_WM_STATE")?, atom(x, "_NET_WM_STATE_FULLSCREEN")?);
    let reply = x.conn.get_property(false, window, state, AtomEnum::ATOM, 0, 64).map_err(os)?.reply().map_err(os)?;
    Ok(reply.value32().is_some_and(|mut atoms| atoms.any(|atom| atom == fullscreen)))
}

/// `GetImage` of the window: what it shows (with a compositor, all of it).
pub fn capture(window: WindowId) -> Result<Image> {
    let (x, window) = (x11()?, window.0 as Window);
    let geometry = x.conn.get_geometry(window).map_err(os)?.reply().map_err(os)?;
    if geometry.width == 0 || geometry.height == 0 {
        return Err(Error::Os("the window has no visible area".into()));
    }
    let image = x
        .conn
        .get_image(ImageFormat::Z_PIXMAP, window, 0, 0, geometry.width, geometry.height, !0)
        .map_err(os)?
        .reply()
        .map_err(|error| Error::Os(format!("X11 can't read the window (unmapped or off screen?): {error}")))?;
    let (width, height) = (u32::from(geometry.width), u32::from(geometry.height));
    let rgba = rgba_of_zpixmap(image.depth, &image.data, width, height)?;
    Ok(Image { width, height, rgba })
}

/// A 24- or 32-bit deep Z pixmap (32 bits a pixel, BGRX in memory) as
/// opaque RGBA.
fn rgba_of_zpixmap(depth: u8, data: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let pixels = width as usize * height as usize;
    if !matches!(depth, 24 | 32) || data.len() < pixels * 4 {
        return Err(Error::Unsupported("a window of a colour depth other than 24 or 32 bits"));
    }
    Ok(data[..pixels * 4].as_chunks::<4>().0.iter().flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255]).collect())
}

pub fn info(window: WindowId) -> Option<Info> {
    let (x, window) = (x11().ok()?, window.0 as Window);
    let attributes = x.conn.get_window_attributes(window).ok()?.reply().ok()?;
    let geometry = x.conn.get_geometry(window).ok()?.reply().ok()?;
    let origin = x.conn.translate_coordinates(window, x.root, 0, 0).ok()?.reply().ok()?;
    let title = |property: Atom, kind: Atom| {
        let reply = x.conn.get_property(false, window, property, kind, 0, 1024).ok()?.reply().ok()?;
        (!reply.value.is_empty()).then(|| String::from_utf8_lossy(&reply.value).into_owned())
    };
    let title = atom(x, "_NET_WM_NAME")
        .ok()
        .zip(atom(x, "UTF8_STRING").ok())
        .and_then(|(name, utf8)| title(name, utf8))
        .or_else(|| title(AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()))
        .unwrap_or_default();
    Some(Info {
        title,
        client: Rect::new(
            f32::from(origin.dst_x),
            f32::from(origin.dst_y),
            f32::from(geometry.width),
            f32::from(geometry.height),
        ),
        visible: attributes.map_state == MapState::VIEWABLE,
    })
}

pub fn attach_icons(_handle: Handle, _icons: &'static Icons, _light: bool) -> Result<()> {
    Err(Error::Unsupported("window icons: the desktop shows the icon of dove's desktop entry"))
}

pub fn set_icon_theme(_light: bool) -> Result<()> {
    Err(Error::Unsupported("window icons: the desktop shows the icon of dove's desktop entry"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn z_pixmaps_read_as_opaque_rgba() {
        // Two pixels, BGRX: red, then blue.
        let data = [0, 0, 255, 0, 255, 0, 0, 0];
        assert_eq!(rgba_of_zpixmap(24, &data, 2, 1).unwrap(), [255, 0, 0, 255, 0, 0, 255, 255]);
        assert!(rgba_of_zpixmap(16, &data, 2, 1).is_err());
        assert!(rgba_of_zpixmap(32, &data, 3, 1).is_err());
    }
}
