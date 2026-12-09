//! Using the computer for an agent: other apps' windows, screenshots, mouse
//! and keyboard input, the clipboard, UI elements, a global stop key.
//!
//! Coordinates are physical screen pixels (on macOS, the display's points:
//! what `CGEvent` and the window list count in). A [`WindowId`] is an
//! `HWND` on Windows, a `CGWindowID` on macOS and an X11 window on Linux.
//!
//! - Windows: Win32 (windows, capture, `SendInput`, the clipboard, a
//!   `RegisterHotKey` Esc) and UI Automation for elements.
//! - macOS: the window list and `CGWindowListCreateImage`, `CGEvent` input,
//!   `NSPasteboard`, the Accessibility API (`AXUIElement`) for elements and
//!   focus, an event tap for Esc. Driving and elements need the
//!   Accessibility permission, screenshots and window titles the Screen
//!   Recording one; an op without them fails saying which to grant.
//! - Linux on X11 (x11rb): EWMH for windows and focus, `GetImage`, XTest
//!   input, the CLIPBOARD selection, a key grab for Esc, AT-SPI over D-Bus
//!   for elements. Wayland lets no app see or drive another's windows:
//!   [`check`] says so and nothing here works there.

use std::time::Instant;

use crate::Result;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as imp;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use self::macos as imp;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use self::linux as imp;

/// A top-level window: an `HWND`, a `CGWindowID`, an X11 window.
pub type WindowId = isize;

/// What this OS calls the tree [`ui_tree`] reads, for messages.
pub const ELEMENTS: &str = if cfg!(windows) {
    "UI Automation"
} else if cfg!(target_os = "macos") {
    "Accessibility"
} else {
    "AT-SPI"
};

/// The key apps' shortcuts use on macOS (⌘) can be pressed ([`VK_META`]);
/// elsewhere that key (Windows, Super) acts on the whole system.
pub const COMMAND_KEY: bool = cfg!(target_os = "macos");

/// Virtual-key codes of the modifiers. Keys are named by the virtual-key
/// numbering Windows uses (letters and digits are their ASCII capitals,
/// `0x70` is F1, …): each OS maps them to its own codes.
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
/// ⌘ on macOS, the Windows or Super key elsewhere.
pub const VK_META: u16 = 0x5B;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_TAB: u16 = 0x09;
pub const VK_ESCAPE: u16 = 0x1B;

/// Whether this session lets dove see and drive other apps at all: `Err`
/// says why not (Wayland, no X display).
pub fn check() -> Result<()> {
    imp::check()
}

/// Whether [`check`] passes.
pub fn supported() -> bool {
    check().is_ok()
}

/// Whether other apps' windows can be read past their list (what kind of
/// window, its elements): [`supported`], and on macOS the Accessibility
/// permission.
pub fn reads_windows() -> bool {
    #[cfg(target_os = "macos")]
    return supported() && imp::reads_windows();
    #[cfg(not(target_os = "macos"))]
    supported()
}

/// Read the keyboard layout that [`press`] sends chords on, where the OS
/// can't map a key when it's pressed (macOS). On the main thread: at start
/// and whenever the layout changes.
pub fn read_keyboard_layout() {
    #[cfg(target_os = "macos")]
    imp::read_keyboard_layout();
}

/// A rectangle in screen pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// Whether a window takes the pointer at `point`, a point of `area` (its box
/// on screen, `border` pixels of border included): its input region `input`
/// (rectangles from the window's origin, inside the border) holds the point.
/// A click-through window's region is empty: the click goes on below it.
// Only X11 says its windows' input regions.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn input_holds(area: Rect, border: i32, input: &[Rect], point: (i32, i32)) -> bool {
    let at = (point.0 - area.x - border, point.1 - area.y - border);
    input.iter().any(|rect| rect.contains(at))
}

/// Pixels, top-down, four bytes (RGBA) each.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image({}×{})", self.width, self.height)
    }
}

/// A top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub id: WindowId,
    pub title: String,
    /// Its program's executable name: `notepad.exe`, `TextEdit`, `gedit`.
    pub process: String,
    pub pid: u32,
    /// The visible frame, in screen pixels.
    pub bounds: Rect,
    pub visible: bool,
    pub minimized: bool,
    pub foreground: bool,
    /// One of dove's own windows: this process's, or another dove's.
    pub dove: bool,
}

impl Window {
    /// `window 65812 "Untitled - Notepad"`, as messages name it.
    pub fn describe(&self) -> String {
        format!("window {} \"{}\"", self.id, self.title)
    }
}

/// Whether a program `process` (an executable name) is dove.
fn is_dove(process: &str) -> bool {
    let stem = process.rsplit_once('.').map_or(process, |(stem, _)| stem);
    stem.eq_ignore_ascii_case("dove")
}

/// A monitor's area in screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub rect: Rect,
    pub primary: bool,
}

/// The top-level windows, front to back.
pub fn windows() -> Result<Vec<Window>> {
    imp::windows()
}

/// The monitors, the primary first.
pub fn monitors() -> Result<Vec<Monitor>> {
    imp::monitors()
}

/// Whether window `id` still exists (shown or not).
pub fn exists(id: WindowId) -> bool {
    imp::exists(id)
}

/// Window `id`'s visible frame now, while it is shown and not minimized.
pub fn frame(id: WindowId) -> Option<Rect> {
    imp::frame(id)
}

/// Window `id`'s icon (64 px at most a side): the one it shows, else its
/// program's.
pub fn icon(id: WindowId) -> Option<Image> {
    imp::icon(id)
}

/// Bring `window` to the front with the keyboard focus; `Err` says what is
/// in front instead.
pub fn focus(window: &Window) -> Result<()> {
    imp::focus(window)
}

/// `Ok` while `window` (or a popup of it: a menu, a dropdown, a window it
/// owns) has the keyboard focus; else `Err` naming the window that has it.
pub fn foreground_is(window: &Window) -> Result<()> {
    imp::foreground_is(window)
}

/// Whether a click at `point` lands on `window` or a popup of it.
pub fn reaches(window: &Window, point: (i32, i32)) -> bool {
    imp::reaches(window, point)
}

/// `Ok` when a click at `point` lands on `window` (or a popup of it),
/// bringing the window to the front once when something else covers the
/// point; else `Err` saying what is there instead.
pub fn point_on(window: &Window, point: (i32, i32)) -> Result<()> {
    imp::point_on(window, point)
}

/// `area` (screen pixels) of `window` as the window draws itself where
/// the OS can tell (also when covered), else as the screen shows it.
pub fn capture_window(window: &Window, area: Rect) -> Result<Image> {
    imp::capture_window(window, area)
}

/// `area` (screen pixels) as the screen shows it.
pub fn capture_screen(area: Rect) -> Result<Image> {
    imp::capture_screen(area)
}

/// Window `id` alone as it draws itself (also where it is covered or
/// off-screen), its visible frame; `None` when it can't be had.
pub fn print_window(id: WindowId) -> Option<Image> {
    imp::print_window(id)
}

/// A mouse button, as the user has them (swapped buttons kept swapped).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    /// `left`, `right` or `middle`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" => Some(Self::Middle),
            _ => None,
        }
    }
}

/// Move the pointer to `point`; `Err` when the OS didn't let it move.
pub fn move_pointer(point: (i32, i32)) -> Result<()> {
    imp::move_pointer(point)
}

/// Press and release `button` where the pointer is: the `nth` click of a
/// double (2) or triple (3) click, for the OSes that are told which.
pub fn click(button: MouseButton, nth: u32) -> Result<()> {
    imp::click(button, nth)
}

/// Press (`down`) or release `button` where the pointer is.
pub fn mouse_button(button: MouseButton, down: bool) -> Result<()> {
    imp::mouse_button(button, down)
}

/// One wheel notch where the pointer is: down (`forward`) or up, or with
/// `horizontal` right (`forward`) or left.
pub fn scroll(horizontal: bool, forward: bool) -> Result<()> {
    imp::scroll(horizontal, forward)
}

/// Type `text` into what has the keyboard focus: `\n` presses Enter,
/// `\t` Tab, every other character is typed as itself.
pub fn type_text(text: &str) -> Result<()> {
    imp::type_text(text)
}

/// The key of a chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A virtual-key code (see [`VK_SHIFT`]).
    Vk(u16),
    /// A character, sent as the key the keyboard layout types it with
    /// (`/`, `[`, `é`).
    Char(char),
}

/// Hold `mods` (virtual-key codes of modifiers), press and release `key`,
/// release `mods`.
pub fn press(mods: &[u16], key: Key) -> Result<()> {
    imp::press(mods, key)
}

/// The clipboard's text; `None` when it holds none.
pub fn clipboard_text() -> Result<Option<String>> {
    imp::clipboard_text()
}

/// Put `text` on the clipboard.
pub fn set_clipboard_text(text: &str) -> Result<()> {
    imp::set_clipboard_text(text)
}

/// A live UI element of another app (a UI Automation element, an
/// `AXUIElement`, an AT-SPI accessible).
#[derive(Clone)]
pub struct Element(imp::Element);

/// An element as a tree read found it, carrying `E` (the live element).
#[derive(Debug)]
pub struct Node<E = Element> {
    /// UI Automation's names for roles (`Button`, `Edit`, `CheckBox`,
    /// `Text`, `Window`, …), which every OS's roles map to.
    pub role: &'static str,
    pub name: String,
    pub value: Option<String>,
    pub rect: Rect,
    pub focused: bool,
    pub enabled: bool,
    pub password: bool,
    pub toggled: Option<bool>,
    pub focusable: bool,
    pub children: Vec<Node<E>>,
    pub element: E,
}

/// How long a tree read waits for an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Patience {
    /// An app driven: five seconds for each answer.
    Driving,
    /// A glance while something else waits: half a second.
    Glance,
}

/// The element tree of window `id`.
pub fn ui_tree(id: WindowId, patience: Patience) -> Result<Node> {
    imp::ui_tree(id, patience)
}

/// The element at `point`, when one can be told.
pub fn element_at(point: (i32, i32)) -> Option<Element> {
    imp::element_at(point).map(Element)
}

/// The element with the keyboard focus, when one can be told.
pub fn focused_element() -> Option<Element> {
    imp::focused_element().map(Element)
}

impl Element {
    /// The tree under this element.
    pub fn tree(&self) -> Result<Node> {
        imp::element_tree(&self.0)
    }

    /// Its bounds now; `Err` when it is gone.
    pub fn bounds(&self) -> Result<Rect> {
        self.0.bounds()
    }

    /// Its role, as [`Node::role`].
    pub fn role(&self) -> &'static str {
        self.0.role()
    }

    pub fn name(&self) -> String {
        self.0.name()
    }

    /// A field for a password.
    pub fn is_password(&self) -> bool {
        self.0.is_password()
    }

    /// Give it the keyboard focus.
    pub fn focus(&self) -> Result<()> {
        self.0.focus()
    }

    /// Press it without the pointer: invoke, toggle, select or expand it,
    /// saying which (`Invoked`); `None` when it offers none of them.
    pub fn press(&self) -> Option<&'static str> {
        self.0.press()
    }

    /// Where a click reaches it: its middle when the element itself is
    /// there, else a point the app says is clickable; `None` without one.
    pub fn click_point(&self) -> Option<(i32, i32)> {
        self.0.click_point()
    }
}

/// A top-level window of a program a wait looks at, as far as listing it
/// tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TopWindow {
    /// Its id, as [`windows`] lists it.
    pub id: WindowId,
    pub pid: u32,
    /// Its window class: `#32770` for a Windows dialog box; on macOS its
    /// Accessibility subrole (`AXDialog`, `AXStandardWindow`); on X11 its
    /// `_NET_WM_WINDOW_TYPE` (`dialog`, `normal`).
    pub class: String,
    pub title: String,
    /// It is there to be seen: visible, not minimized, with an area.
    pub shown: bool,
    /// It has a title bar.
    pub caption: bool,
    /// Its title bar has a minimize or a maximize box, as a program's main
    /// window has.
    pub sizes: bool,
    /// A floating tool window, kept off the taskbar.
    pub tool: bool,
    /// It belongs to another window, which it stays in front of.
    pub owned: bool,
    /// The window it belongs to is disabled while it is up: it is modal.
    pub modal: bool,
}

/// The top-level windows of the processes `pids` (ascending), front to
/// back. Costs a listing of the desktop's windows; nothing is asked of the
/// programs themselves.
pub fn top_windows(pids: &[u32]) -> Vec<TopWindow> {
    if check().is_err() {
        return Vec::new();
    }
    imp::top_windows(pids)
}

/// Whether window `id` is still up.
pub fn is_open(id: WindowId) -> bool {
    imp::is_open(id)
}

/// A child control of a window, as Win32 lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Control {
    /// Its window class: `Button`, `Static`, `Edit`, `msctls_progress32`
    /// (WinForms wraps them: `WindowsForms10.BUTTON.app.0.141b42a_r6_ad1`).
    pub class: String,
    /// Its window style: for a button, which kind.
    pub style: u32,
    /// Its control id in the dialog.
    pub id: i32,
    pub text: String,
    pub enabled: bool,
}

/// What a window's own controls say, read without its element tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Controls {
    /// The visible child controls, in the window's own order (Windows
    /// only: elsewhere a window's parts are only in its element tree).
    pub controls: Vec<Control>,
    /// The control id the dialog names as its default button.
    pub default: Option<i32>,
    /// The window didn't answer when asked (it is hung, or busy for
    /// seconds): only what the OS itself keeps of it was read, and its
    /// element tree is not to be asked.
    pub unanswered: bool,
}

/// What window `id`'s child controls say, read by `until`; `None` when it
/// is gone. A window that doesn't answer is asked nothing more.
pub fn controls(id: WindowId, until: Instant) -> Option<Controls> {
    imp::controls(id, until)
}

/// Whether process `pid` runs with more rights than dove (as
/// administrator, when dove doesn't): its windows can be listed and their
/// text read, but the OS keeps a program with fewer rights from picturing
/// them or pressing their buttons.
pub fn outranks(pid: u32) -> bool {
    imp::outranks(pid)
}

/// What a Win32 child control is to someone reading a dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// A push button; `true` when its style marks it the default.
    Button(bool),
    /// A check box or a radio button: a choice, named by its label.
    Choice,
    /// A label, or a group's title. Windows keeps its text itself.
    Text,
    /// A text box, whose text only the control can say; `true` when it
    /// is there to be read and not typed into (a licence).
    Box(bool),
    /// A text box for a password: never read.
    Secret,
    Progress,
    /// Something that only holds other controls (a page of a wizard, the
    /// surface a task dialog draws on).
    Holder,
    Other,
}

/// Which [`Part`] a control of window class `class` and `style` is.
pub fn part(class: &str, style: u32) -> Part {
    /// `ES_PASSWORD`, `ES_READONLY`.
    const PASSWORD: u32 = 0x20;
    const READ_ONLY: u32 = 0x800;
    let class = class.to_ascii_lowercase();
    // A framework's wrapper names the Win32 class inside dots.
    let is = |name: &str| class == name || class.contains(&format!(".{name}."));
    if is("button") {
        // The low four bits are the button's kind (`BS_PUSHBUTTON` …).
        return match style & 0xF {
            0x1 | 0xD | 0xF => Part::Button(true),
            0x0 | 0xA | 0xB | 0xC | 0xE => Part::Button(false),
            0x7 => Part::Text,
            _ => Part::Choice,
        };
    }
    if is("static") || is("syslink") {
        Part::Text
    } else if is("edit") {
        if style & PASSWORD != 0 { Part::Secret } else { Part::Box(style & READ_ONLY != 0) }
    } else if class.starts_with("richedit") || class.contains(".richedit") {
        Part::Box(style & READ_ONLY != 0)
    } else if is("msctls_progress32") {
        Part::Progress
    } else if class == "#32770" || class == "directuihwnd" || class == "ctrlnotifysink" {
        Part::Holder
    } else {
        Part::Other
    }
}

/// While on, the Esc key pressed anywhere calls the [`on_stop_key`]
/// handler instead of reaching the app in front.
pub fn stop_key(on: bool) {
    StopKey::update(|want| want.on = on);
}

/// What Esc does while [`stop_key`] is on (the last handler set wins).
pub fn on_stop_key(handler: impl Fn() + Send + Sync + 'static) {
    *STOP_HANDLER.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(handler));
}

type Handler = Box<dyn Fn() + Send + Sync>;

static STOP_HANDLER: std::sync::Mutex<Option<Handler>> = std::sync::Mutex::new(None);

/// Called by the OS layer on each Esc while the stop key is held.
fn stop_key_pressed() {
    if let Some(handler) = STOP_HANDLER.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
        handler();
    }
}

/// Run `send` with the stop key lifted, so that Esc sent by `send` reaches
/// the app in front.
pub fn stop_key_suspended<R>(send: impl FnOnce() -> R) -> R {
    StopKey::update(|want| want.suspended += 1);
    let result = send();
    StopKey::update(|want| want.suspended = want.suspended.saturating_sub(1));
    result
}

/// The stop key's wanted state: on, unless a send of Esc lifted it.
#[derive(Default)]
struct StopKey {
    on: bool,
    suspended: u32,
}

impl StopKey {
    fn held(&self) -> bool {
        self.on && self.suspended == 0
    }

    /// Apply `change` and have the OS hold the key or not, accordingly;
    /// one change at a time, so the last one is what the OS has.
    fn update(change: impl FnOnce(&mut StopKey)) {
        static WANT: std::sync::Mutex<StopKey> = std::sync::Mutex::new(StopKey { on: false, suspended: 0 });
        let mut want = WANT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut want);
        imp::hold_stop_key(want.held());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_have_a_middle_and_contain_their_points() {
        let r = Rect { x: 10, y: 20, w: 100, h: 50 };
        assert_eq!(r.center(), (60, 45));
        assert!(r.contains((10, 20)) && r.contains((109, 69)) && !r.contains((110, 20)) && !r.contains((9, 30)));
        assert!(Rect { x: 0, y: 0, w: 0, h: 5 }.is_empty() && !r.is_empty());
    }

    #[test]
    fn dove_is_told_by_its_executable() {
        assert!(is_dove("dove.exe") && is_dove("DOVE") && is_dove("dove"));
        assert!(!is_dove("dovecot") && !is_dove("notepad.exe"));
    }

    #[test]
    fn buttons_parse() {
        assert_eq!(MouseButton::parse("left"), Some(MouseButton::Left));
        assert_eq!(MouseButton::parse("middle"), Some(MouseButton::Middle));
        assert_eq!(MouseButton::parse("back"), None);
    }

    #[test]
    fn controls_are_told_apart_by_class_and_style() {
        assert_eq!(part("Button", 0x5001_0000), Part::Button(false));
        assert_eq!(part("Button", 0x5001_0001), Part::Button(true));
        assert_eq!(part("Button", 0x5001_000E), Part::Button(false), "a command link");
        assert_eq!(part("Button", 0x5001_000F), Part::Button(true));
        assert_eq!(part("Button", 0x5001_000B), Part::Button(false), "drawn by its owner");
        assert_eq!(part("Button", 0x5001_0003), Part::Choice, "a check box");
        assert_eq!(part("Button", 0x5001_0009), Part::Choice, "a radio button");
        assert_eq!(part("Button", 0x5000_0007), Part::Text, "a group box");
        assert_eq!(part("Static", 0x5000_0000), Part::Text);
        assert_eq!(part("SysLink", 0), Part::Text);
        assert_eq!(part("Edit", 0x0080), Part::Box(false));
        assert_eq!(part("Edit", 0x0804), Part::Box(true), "read-only, many lines: a licence");
        assert_eq!(part("Edit", 0x00A0), Part::Secret);
        assert_eq!(part("RICHEDIT50W", 0), Part::Box(false));
        assert_eq!(part("RichEdit20A", 0x5021_0844), Part::Box(true));
        assert_eq!(part("msctls_progress32", 0), Part::Progress);
        assert_eq!(part("WindowsForms10.BUTTON.app.0.141b42a_r6_ad1", 0), Part::Button(false));
        assert_eq!(part("WindowsForms10.STATIC.app.0.141b42a_r6_ad1", 0), Part::Text);
        assert_eq!(part("WindowsForms10.msctls_progress32.app.0.141b42a_r6_ad1", 0), Part::Progress);
        assert_eq!(part("#32770", 0), Part::Holder, "a wizard's page inside its window");
        assert_eq!(part("DirectUIHWND", 0), Part::Holder, "what a task dialog draws on");
        assert_eq!(part("SysListView32", 0), Part::Other);
        assert_eq!(part("ButtonBar", 0), Part::Other);
    }

    #[test]
    fn the_stop_key_is_held_while_on_and_not_lifted() {
        let mut want = StopKey::default();
        assert!(!want.held());
        want.on = true;
        assert!(want.held());
        want.suspended = 1;
        assert!(!want.held());
    }

    /// Nothing that isn't there is found, on every OS (and where the
    /// desktop can't be reached at all).
    #[test]
    fn missing_windows_and_processes_are_nothing() {
        assert!(!outranks(std::process::id()));
        assert!(!outranks(u32::MAX), "a process that can't be asked");
        assert!(top_windows(&[]).is_empty());
        let soon = Instant::now() + std::time::Duration::from_millis(100);
        assert!(!is_open(0) && !exists(0) && controls(0, soon).is_none() && print_window(0).is_none() && frame(0).is_none());
    }

    #[test]
    fn a_click_lands_only_inside_the_input_region() {
        // A window at (100, 50) with a 2-pixel border.
        let area = Rect { x: 100, y: 50, w: 204, h: 104 };
        let whole = [Rect { x: -2, y: -2, w: 204, h: 104 }];
        assert!(input_holds(area, 2, &whole, (100, 50)) && input_holds(area, 2, &whole, (303, 153)));
        // dove's outline takes nothing: the click is the window's below it.
        assert!(!input_holds(area, 2, &[], (150, 100)));
        // The dock takes its cards, not the transparent margin around them.
        let card = [Rect { x: 20, y: 10, w: 50, h: 30 }];
        assert!(input_holds(area, 2, &card, (122, 62)));
        assert!(!input_holds(area, 2, &card, (121, 62)) && !input_holds(area, 2, &card, (172, 62)));
    }
}
