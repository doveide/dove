//! What another program's windows tell without driving them: which
//! top-level windows a set of processes shows, and of one that may be a
//! dialog its text, its buttons and a picture of it. A wait on a program
//! reads these to find it stopped at a dialog (`tools/waiting/desktop.rs`).
//!
//! The reading is Win32 and UI Automation (`win.rs`); every function
//! here answers on every platform, with nothing where windows can't be
//! listed (macOS has no computer use yet, Linux no window listing).
//! [`WATCHED`] says which it is.

use std::{sync::Arc, time::Instant};

#[cfg(any(windows, test))]
use super::Node;

/// Whether the windows of a program are looked at on this platform.
pub(crate) const WATCHED: bool = cfg!(windows);

/// A top-level window, as far as listing it tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TopWindow {
    /// Its handle, as the `computer` tool's `windows` lists it.
    pub id: isize,
    pub pid: u32,
    /// Its window class: `#32770` for a dialog box.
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

/// A button of a dialog that can be pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    /// Its label, as the `computer` tool finds it (`OK`, `Retry`).
    pub name: String,
    /// The one Enter presses.
    pub default: bool,
}

/// A window as it looked: a PNG.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub png: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}×{}, {} bytes)", self.width, self.height, self.png.len())
    }
}

/// What a window says and offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Contents {
    /// Its text, a line per piece.
    pub text: String,
    /// The buttons that can be pressed (disabled ones left out).
    pub buttons: Vec<Button>,
    /// It shows a progress bar: it is working, not asking.
    pub busy: bool,
    /// It has the shape of a message box: labels, and buttons that each
    /// give one of the standard answers (OK, Cancel, Yes, No, Retry, …),
    /// with nothing to type into, tick or pick from.
    pub plain: bool,
    /// It shows a text to read and not to edit, as an installer's page
    /// shows its licence.
    pub licence: bool,
    /// The window did not answer when asked: this is what could be read
    /// without it (labels and buttons, kept by Windows itself).
    pub unanswered: bool,
}

#[cfg(any(windows, test))]
impl Contents {
    /// Whether there is nothing more to look for: it has both text and
    /// buttons.
    pub(crate) fn complete(&self) -> bool {
        !self.text.is_empty() && !self.buttons.is_empty()
    }

    /// These contents, read from a window's controls, with what only its
    /// UI Automation `tree` says: the text or the buttons the controls
    /// lack, and which button is the default.
    pub(crate) fn with(mut self, tree: Contents) -> Contents {
        if self.buttons.is_empty() {
            self.buttons = tree.buttons;
        } else if !self.buttons.iter().any(|button| button.default) {
            for button in &mut self.buttons {
                button.default = tree.buttons.iter().any(|other| other.default && other.name == button.name);
            }
        }
        if self.text.is_empty() {
            self.text = tree.text;
        }
        self.busy |= tree.busy;
        self
    }
}

/// The top-level windows of the processes `pids` (in ascending order),
/// front to back. None where windows can't be listed.
pub(crate) fn windows_of(pids: &[u32]) -> Vec<TopWindow> {
    #[cfg(windows)]
    {
        super::win::windows_of(pids)
    }
    #[cfg(not(windows))]
    {
        let _ = pids;
        Vec::new()
    }
}

/// What window `id` says and offers, read by `until` at the latest;
/// `None` when it can't be read (it is gone, or this platform reads no
/// windows). A window that doesn't answer is read as far as Windows
/// itself knows it, and says so ([`Contents::unanswered`]).
pub(crate) fn read(id: isize, until: Instant) -> Option<Contents> {
    #[cfg(windows)]
    {
        super::win::read_dialog(id, until)
    }
    #[cfg(not(windows))]
    {
        let _ = (id, until);
        None
    }
}

/// Window `id` alone, as it draws itself: also where it is covered or
/// off-screen. `None` when it can't be captured. Asked of a window that
/// answers only: the window itself does the drawing.
pub(crate) fn picture(id: isize) -> Option<Picture> {
    #[cfg(windows)]
    {
        super::win::picture(id)
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        None
    }
}

/// Whether window `id` is still up.
pub(crate) fn open(id: isize) -> bool {
    #[cfg(windows)]
    {
        super::win::is_open(id)
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        false
    }
}

/// Whether process `pid` runs with more rights than dove (as
/// administrator, when dove doesn't): its windows can be listed and
/// their text read, but Windows keeps a program with fewer rights from
/// picturing them or pressing their buttons.
pub(crate) fn outranks(pid: u32) -> bool {
    #[cfg(windows)]
    {
        super::win::outranks(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

/// Most text kept of one control, and of a window in all.
#[cfg(any(windows, test))]
const PIECE_CHARS: usize = 1200;
#[cfg(any(windows, test))]
const TEXT_CHARS: usize = 3000;
/// Most buttons kept.
#[cfg(any(windows, test))]
const MAX_BUTTONS: usize = 12;

/// A child control of a window, as Win32 lists it.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Control {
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

/// What a control is to someone reading a dialog.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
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
#[cfg(any(windows, test))]
pub(crate) fn part(class: &str, style: u32) -> Part {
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

/// The ids Windows gives the buttons of a message box, which a dialog
/// returns as its answer: `IDOK` to `IDCONTINUE`.
#[cfg(any(windows, test))]
const ANSWERS: std::ops::RangeInclusive<i32> = 1..=11;

/// A control's label as it reads: without the `&` that marks its access
/// key, on one line.
#[cfg(any(windows, test))]
fn label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                out.push('&');
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collects a window's [`Contents`] piece by piece, within the limits.
#[cfg(any(windows, test))]
#[derive(Default)]
struct Reading {
    contents: Contents,
    chars: usize,
}

#[cfg(any(windows, test))]
impl Reading {
    fn text(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n");
        let text = text.trim();
        if text.is_empty() || self.chars >= TEXT_CHARS || self.contents.text.lines().next_back() == Some(text) {
            return;
        }
        let room = PIECE_CHARS.min(TEXT_CHARS - self.chars);
        let count = text.chars().count();
        let mut piece: String = text.chars().take(room).collect();
        if count > room {
            piece.push('…');
        }
        self.chars += count.min(room);
        if !self.contents.text.is_empty() {
            self.contents.text.push('\n');
        }
        self.contents.text.push_str(&piece);
    }

    fn button(&mut self, name: &str, default: bool) {
        let name = label(name);
        if !name.is_empty() && self.contents.buttons.len() < MAX_BUTTONS {
            self.contents.buttons.push(Button { name, default });
        }
    }

    /// The contents, with one default button at most: the first marked.
    fn done(mut self) -> Contents {
        let mut found = false;
        for button in &mut self.contents.buttons {
            button.default &= !found;
            found |= button.default;
        }
        self.contents
    }
}

/// What a window with the child `controls` (every visible one) says and
/// offers; `default_id` is the control id its dialog names as the default
/// button. Where that names no button (a message box with OK alone gives
/// its button another id), the buttons' styles say which it is.
#[cfg(any(windows, test))]
pub(crate) fn from_controls(controls: &[Control], default_id: Option<i32>) -> Contents {
    let pressable = |control: &Control| control.enabled && matches!(part(&control.class, control.style), Part::Button(_));
    let default_id = default_id.filter(|id| controls.iter().any(|control| control.id == *id && pressable(control)));
    let mut reading = Reading::default();
    // A message box until something says otherwise.
    let mut plain = true;
    for control in controls {
        match part(&control.class, control.style) {
            Part::Button(styled) => {
                plain &= ANSWERS.contains(&control.id);
                if control.enabled {
                    reading.button(&control.text, default_id.map_or(styled, |id| id == control.id));
                }
            }
            Part::Choice => {
                plain = false;
                let name = label(&control.text);
                if !name.is_empty() {
                    reading.text(&format!("( ) {name}"));
                }
            }
            Part::Text => reading.text(&control.text),
            Part::Box(read_only) => {
                plain = false;
                reading.contents.licence |= read_only && !control.text.trim().is_empty();
                reading.text(&control.text);
            }
            Part::Progress => reading.contents.busy = true,
            Part::Holder => {}
            Part::Secret | Part::Other => plain = false,
        }
    }
    reading.contents.plain = plain && !reading.contents.buttons.is_empty();
    reading.done()
}

/// What a window whose UI Automation tree is `root` says and offers: for
/// one drawn without child controls (a task dialog, a toolkit's own).
/// The default button is the one with the keyboard focus.
#[cfg(any(windows, test))]
pub(crate) fn from_tree<E>(root: &Node<E>) -> Contents {
    fn walk<E>(node: &Node<E>, reading: &mut Reading) {
        match node.role {
            // The frame's own controls, not the dialog's.
            "TitleBar" | "MenuBar" | "Menu" | "ScrollBar" | "ToolTip" => return,
            "Button" | "SplitButton" => {
                if node.enabled {
                    reading.button(&node.name, node.focused);
                }
                return;
            }
            "CheckBox" | "RadioButton" => {
                let name = label(&node.name);
                if !name.is_empty() {
                    reading.text(&format!("{} {name}", if node.toggled == Some(true) { "(x)" } else { "( )" }));
                }
                return;
            }
            "Text" => reading.text(&node.name),
            "Edit" | "Document" if !node.password => {
                if let Some(value) = &node.value {
                    reading.text(value);
                }
            }
            "ProgressBar" => reading.contents.busy = true,
            _ => {}
        }
        for child in &node.children {
            walk(child, reading);
        }
    }
    let mut reading = Reading::default();
    for child in &root.children {
        walk(child, &mut reading);
    }
    reading.done()
}

#[cfg(test)]
mod tests {
    use super::{super::Rect, *};

    fn control(class: &str, style: u32, id: i32, text: &str) -> Control {
        Control { class: class.into(), style, id, text: text.into(), enabled: true }
    }

    fn names(contents: &Contents) -> Vec<(&str, bool)> {
        contents.buttons.iter().map(|button| (button.name.as_str(), button.default)).collect()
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
    fn a_message_box_reads_as_its_text_and_buttons() {
        // `MessageBoxW(…, MB_YESNOCANCEL | MB_ICONWARNING | MB_DEFBUTTON2)`.
        let controls = [
            control("Button", 0x5001_0000, 6, "&Yes"),
            control("Button", 0x5001_0001, 7, "&No"),
            control("Button", 0x5001_0000, 2, "Cancel"),
            control("Static", 0x5000_0003, 20, ""),
            control("Static", 0x5000_2080, 65535, "Save changes to scene.dat?\r\nThey are lost otherwise."),
        ];
        let contents = from_controls(&controls, Some(7));
        assert_eq!(contents.text, "Save changes to scene.dat?\nThey are lost otherwise.");
        assert_eq!(names(&contents), [("Yes", false), ("No", true), ("Cancel", false)]);
        assert!(!contents.busy && contents.plain && !contents.licence && !contents.unanswered);
        // Without the dialog's word, the style says which is the default.
        assert_eq!(names(&from_controls(&controls, None)), [("Yes", false), ("No", true), ("Cancel", false)]);
        // The dialog's word wins over a stale style.
        assert_eq!(names(&from_controls(&controls, Some(2))), [("Yes", false), ("No", false), ("Cancel", true)]);
        // `MessageBoxW(…, MB_OK)`: the dialog says its default is id 1, and
        // gives its one button id 2. The button's style still says it.
        let ok = [control("Button", 0x5003_0001, 2, "OK"), control("Static", 0x5000_2080, 65535, "Saved.")];
        assert_eq!(names(&from_controls(&ok, Some(1))), [("OK", true)]);
        let mut greyed = control("Button", 0x5001_0001, 1, "Next >");
        greyed.enabled = false;
        let wizard = [greyed, control("Button", 0x5001_0000, 2, "Cancel")];
        assert_eq!(names(&from_controls(&wizard, Some(1))), [("Cancel", false)], "a default that can't be pressed is none");
    }

    /// What tells a message box from a program whose own window is a
    /// dialog box: only labels, and only buttons that give an answer.
    #[test]
    fn the_shape_of_a_message_box_is_labels_and_standard_answers() {
        let labels = control("Static", 0, 65535, "Disk full.");
        let plain = |controls: &[Control]| from_controls(controls, None).plain;
        assert!(plain(&[labels.clone(), control("Button", 1, 1, "OK")]));
        assert!(plain(&[labels.clone(), control("Button", 0, 4, "&Retry"), control("Button", 0, 2, "Cancel"), control("Button", 0, 9, "Help")]));
        // A task dialog: its answers are buttons, its text is drawn on a surface of its own.
        assert!(plain(&[control("DirectUIHWND", 0, 0, ""), control("CtrlNotifySink", 0, 0, ""), control("Button", 0, 6, "&Yes"), control("Button", 0, 7, "&No")]));
        // A wizard's page inside its window, with Back, Next and Cancel.
        assert!(plain(&[control("#32770", 0, 0, ""), labels.clone(), control("Button", 0, 3, "< &Back"), control("Button", 1, 1, "&Next >"), control("Button", 0, 2, "Cancel")]));
        assert!(!plain(std::slice::from_ref(&labels)), "nothing to press");
        assert!(!plain(&[labels.clone(), control("Button", 0, 1000, "&Add")]), "a button of the program's own");
        assert!(!plain(&[labels.clone(), control("Button", 1, 1, "OK"), control("Edit", 0x80, 1001, "")]), "something to type into");
        assert!(!plain(&[labels.clone(), control("Button", 1, 1, "OK"), control("Button", 3, 1002, "Remember")]), "something to tick");
        assert!(!plain(&[labels.clone(), control("Button", 1, 1, "OK"), control("SysListView32", 0, 1003, "")]), "something to pick from");
        assert!(!plain(&[labels, control("Button", 1, 1, "OK"), control("Edit", 0xA0, 1004, "")]), "a password to give");
    }

    #[test]
    fn a_wizard_page_reads_as_its_licence_and_the_buttons_that_can_be_pressed() {
        let mut back = control("Button", 0x5001_0000, 3, "< &Back");
        back.enabled = false;
        let controls = [
            back,
            control("Button", 0x5001_0001, 1, "I &Agree"),
            control("Button", 0x5001_0000, 2, "Cancel"),
            control("Static", 0, 1037, "License Agreement"),
            control("Static", 0, 1038, "License Agreement"),
            control("RichEdit20W", 0x5021_0844, 1000, &"All rights reserved. ".repeat(200)),
            control("Button", 0x5001_0003, 1034, "I &accept the terms && conditions"),
            control("Edit", 0x5001_00A0, 1040, "hunter2"),
            control("Button", 0x5000_0007, 1041, "Options"),
            control("SysListView32", 0, 1042, "ignored"),
        ];
        let contents = from_controls(&controls, None);
        assert_eq!(names(&contents), [("I Agree", true), ("Cancel", false)], "a disabled button can't be pressed");
        let lines: Vec<&str> = contents.text.lines().collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[0], "License Agreement", "said once");
        assert!(lines[1].starts_with("All rights reserved.") && lines[1].ends_with('…'), "a long text is cut");
        assert_eq!(lines[1].chars().count(), PIECE_CHARS + 1);
        assert_eq!(lines[2], "( ) I accept the terms & conditions");
        assert_eq!(lines[3], "Options");
        assert!(!contents.text.contains("hunter2"), "a password box is never read");
        assert!(contents.licence && !contents.plain, "a text to read, and more than a message box has");
        let typed = [control("Button", 1, 1, "OK"), control("Edit", 0x80, 5, "C:\\Program Files\\App")];
        assert!(!from_controls(&typed, None).licence, "a text box to type into is no licence");
    }

    #[test]
    fn a_progress_bar_means_the_window_is_working() {
        let controls =
            [control("Static", 0, 1, "Copying files…"), control("msctls_progress32", 0, 2, ""), control("Button", 0, 2, "Cancel")];
        let contents = from_controls(&controls, None);
        assert!(contents.busy);
        assert_eq!(names(&contents), [("Cancel", false)]);
    }

    #[test]
    fn text_is_kept_within_its_limit() {
        let controls: Vec<Control> = (0..10).map(|n| control("Static", 0, n, &format!("{n}{}", "x".repeat(999)))).collect();
        let contents = from_controls(&controls, None);
        assert_eq!(contents.text.lines().count(), 3);
        assert!(contents.text.chars().count() <= TEXT_CHARS + 3);
        let many: Vec<Control> = (0..40).map(|n| control("Button", 0, n, &format!("B{n}"))).collect();
        assert_eq!(from_controls(&many, None).buttons.len(), MAX_BUTTONS);
    }

    fn node(role: &'static str, name: &str, children: Vec<Node<()>>) -> Node<()> {
        Node {
            role,
            name: name.into(),
            value: None,
            rect: Rect::default(),
            focused: false,
            enabled: true,
            password: false,
            toggled: None,
            focusable: false,
            children,
            element: (),
        }
    }

    /// A task dialog has no child controls: UI Automation reads it.
    #[test]
    fn a_window_without_controls_reads_through_its_automation_tree() {
        let mut retry = node("Button", "Try again", vec![node("Text", "Try again", vec![])]);
        retry.focused = true;
        let mut disabled = node("Button", "Details", vec![]);
        disabled.enabled = false;
        let mut remember = node("CheckBox", "Remember my choice", vec![]);
        remember.toggled = Some(true);
        let mut notes = node("Edit", "Notes", vec![]);
        notes.value = Some("line one\r\nline two".into());
        let mut secret = node("Edit", "Password", vec![]);
        secret.value = Some("hunter2".into());
        secret.password = true;
        let tree = node(
            "Window",
            "Upload failed",
            vec![
                node("TitleBar", "", vec![node("Button", "Minimize", vec![]), node("Button", "Close", vec![])]),
                node(
                    "Pane",
                    "",
                    vec![
                        node("Image", "", vec![]),
                        node("Text", "The server refused the upload.", vec![]),
                        node("Text", "Error 403", vec![]),
                        notes,
                        secret,
                        remember,
                        retry,
                        disabled,
                        node("Button", "&Cancel", vec![]),
                    ],
                ),
            ],
        );
        let contents = from_tree(&tree);
        assert_eq!(contents.text, "The server refused the upload.\nError 403\nline one\nline two\n(x) Remember my choice");
        assert_eq!(names(&contents), [("Try again", true), ("Cancel", false)], "the title bar's buttons are the frame's");
        assert!(!contents.busy && !contents.plain, "a message box is told by its controls");
        let working = node("Window", "Setup", vec![node("ProgressBar", "", vec![]), node("Button", "Cancel", vec![])]);
        assert!(from_tree(&working).busy);

        // A task dialog: its buttons are controls, its text is drawn. The
        // tree fills in what the controls don't say, and no more.
        let button = |name: &str, default| Button { name: name.into(), default };
        let controls = Contents { buttons: vec![button("Yes", false), button("No", false)], plain: true, ..Contents::default() };
        let tree = Contents { text: "Save changes?".into(), buttons: vec![button("Yes", false), button("No", true), button("Close", false)], ..Contents::default() };
        assert!(!controls.complete());
        let read = controls.with(tree.clone());
        assert_eq!((read.text.as_str(), names(&read)), ("Save changes?", vec![("Yes", false), ("No", true)]));
        assert!(read.complete() && read.plain, "its shape is its controls'");
        let none = Contents::default().with(tree.clone());
        assert_eq!(none, tree, "a window without controls is all its tree's");
        let whole = Contents { text: "Kept".into(), buttons: vec![button("OK", true)], ..Contents::default() };
        assert_eq!(whole.clone().with(Contents { busy: true, ..tree }), Contents { busy: true, ..whole });
    }
}
