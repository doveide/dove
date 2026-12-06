//! `computer`: see and drive native windows (Windows only). One tool, one
//! `op` per call: list windows, screenshot a window or a monitor, read a
//! window's UI Automation tree, and focus, click, move, drag, scroll, type,
//! press keys, read or set the clipboard.
//!
//! Every op that acts names one window and fails rather than touch
//! another: a point must land on that window (or a popup of it), keys go
//! only while it has the focus, elements are looked up inside it. dove's own
//! windows are only reachable by id, password fields never. Acting ops are
//! `exec` (they ask under `approvals.mode: write`) and hold a
//! [`driving::DriveGuard`], which the IDE shows with a Stop.
//!
//! Before an agent first acts on a window (and again when it moves to
//! another one), the IDE shows a heads-up with the agent's `plan` and a
//! short countdown ([`driving::heads_up`]): Not now fails the op. Off with
//! `computer.headsUp: false` in `config.json`, and where no IDE shows it.

pub(crate) mod dialog;
pub mod driving;
#[cfg(windows)]
mod hotkey;
#[cfg(any(windows, test))]
mod keys;
#[cfg(windows)]
mod win;

use std::sync::Mutex;

use dove_llm::{Json, ToolSpec};
use serde_json::json;

pub use self::dialog::{Button, Picture};
use super::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, util};

/// One per agent: the heads-up it was last cleared for.
#[derive(Default)]
pub struct ComputerTool {
    /// The window the user last let this agent use (Start now or the
    /// countdown); acting on another one asks again.
    cleared: Mutex<Option<isize>>,
}

impl ComputerTool {
    pub fn new() -> Self {
        Self::default()
    }
}

const DESCRIPTION: &str = "See and drive native windows on this computer. `windows` lists them (id, title, process, \
bounds). `screenshot` shows a `window` (or a `monitor`). `tree` reads a window's UI Automation elements (role, name, \
value, bounds, ids like e12). `focus`, `click` (`button`, `count` 2 = double), `move`, `drag` (to `to`), `scroll` \
(`dy`/`dx` notches), `type` (`text`) and `key` (`keys`: \"ctrl+s\", \"alt+f enter\", \"tab*3\") act on the one \
`window` you name and fail rather than touch another. Act on an `element` (an id from `tree`, or its name) where you \
can, else on `x`,`y` in pixels of that window's screenshot. `clipboard_get`/`clipboard_set` only when the user asks. \
dove's own windows only by id; password fields are refused. On acting ops give `plan`: the steps you're about to \
take, this one first, a few words each (\"Click in the text area\", \"Type the greeting\", \"Press Ctrl+S\"); the user \
sees it before you first act on a window and can say Not now.";

/// The ops that only read.
const READ_OPS: [&str; 3] = ["windows", "screenshot", "tree"];

impl Tool for ComputerTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "computer".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["windows", "screenshot", "tree", "focus", "click", "move", "drag", "scroll", "type", "key", "clipboard_get", "clipboard_set"]
                    },
                    "window": { "type": ["string", "integer"], "description": "Window id, or text of its title or process name" },
                    "element": { "type": "string", "description": "Element id from `tree` (e12) or its name" },
                    "role": { "type": "string", "description": "With an element name: its role (Button, Edit, …)" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "to": { "description": "drag: element id/name, or [x, y]" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "count": { "type": "integer" },
                    "dx": { "type": "integer" },
                    "dy": { "type": "integer", "description": "Wheel notches, positive scrolls down" },
                    "text": { "type": "string" },
                    "keys": { "type": "string" },
                    "depth": { "type": "integer", "description": "tree: levels to show (default 30)" },
                    "monitor": { "type": "integer", "description": "screenshot without window: monitor number (default 1)" },
                    "all": { "type": "boolean", "description": "windows: include hidden and untitled ones" },
                    "plan": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Acting ops: the steps you're about to take, this one first, a few words each"
                    }
                },
                "required": ["op"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        let reads = util::str_arg(args, "op").is_some_and(|op| READ_OPS.contains(&op));
        ToolTier { tier: if reads { Tier::Read } else { Tier::Exec }, override_reason: None }
    }

    fn concurrency(&self, args: &Json) -> Concurrency {
        // Input ops share one mouse and keyboard.
        match util::str_arg(args, "op") {
            Some(op) if READ_OPS.contains(&op) => Concurrency::Shared,
            _ => Concurrency::Exclusive,
        }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        #[cfg(windows)]
        {
            win::run(&args, cx, &self.cleared)
        }
        #[cfg(not(windows))]
        {
            let _ = (args, cx, &self.cleared);
            util::err("The computer tool is only available on Windows.")
        }
    }
}

/// A rectangle in physical screen pixels.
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
}

/// Most steps of a `plan` kept, and characters of each.
#[cfg(any(windows, test))]
const PLAN_STEPS: usize = 8;
#[cfg(any(windows, test))]
const STEP_CHARS: usize = 80;

/// `plan`: the steps the model says it is about to take, this op's first;
/// blank ones dropped, at most [`PLAN_STEPS`] of [`STEP_CHARS`] each.
#[cfg(any(windows, test))]
pub(crate) fn plan_arg(args: &Json) -> Vec<String> {
    let Some(steps) = args.get("plan").and_then(Json::as_array) else {
        return Vec::new();
    };
    steps
        .iter()
        .filter_map(Json::as_str)
        .map(|step| step.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|step| !step.is_empty())
        .take(PLAN_STEPS)
        .map(|step| clip(&step, STEP_CHARS))
        .collect()
}

/// `text` cut to `max` characters, with an ellipsis when cut.
#[cfg(any(windows, test))]
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max - 1).collect();
    cut.push('…');
    cut
}

/// `keys` as people write them: `ctrl+s` → `Ctrl+S`, `tab*3` → `Tab ×3`.
#[cfg(any(windows, test))]
fn keys_label(keys: &str) -> String {
    let cap = |part: &str| {
        let mut chars = part.chars();
        chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
    };
    keys.split_whitespace()
        .map(|chord| {
            let (chord, repeat) = chord.split_once('*').map_or((chord, None), |(chord, n)| (chord, Some(n)));
            let chord = chord.split('+').map(cap).collect::<Vec<_>>().join("+");
            match repeat {
                Some(n) => format!("{chord} ×{n}"),
                None => chord,
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// An `element` as a step names it: “Save”, or `element e12` for an id.
#[cfg(any(windows, test))]
fn element_label(spec: &str) -> String {
    let spec = spec.trim();
    let id = spec.strip_prefix(['e', 'E']).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if id { format!("element {spec}") } else { format!("“{}”", clip(spec, 40)) }
}

/// What an acting op does, as a step the user reads: `Click “Save”`,
/// `Type “Hello”`, `Press Ctrl+S`. The heads-up and the step list show it
/// where the model gave no `plan`.
#[cfg(any(windows, test))]
pub(crate) fn step_of(op: &str, args: &Json) -> String {
    let element = util::str_arg(args, "element").filter(|spec| !spec.trim().is_empty()).map(element_label);
    let at = || match (util::num_arg(args, "x"), util::num_arg(args, "y")) {
        (Some(x), Some(y)) => Some(format!("{},{}", x.round(), y.round())),
        _ => None,
    };
    let place = || element.clone().or_else(|| at().map(|at| format!("at {at}")));
    let with = |verb: &str, what: Option<String>| what.map_or_else(|| verb.to_owned(), |what| format!("{verb} {what}"));
    match op {
        "focus" => with("Focus", element.clone().or_else(|| Some("the window".into()))),
        "click" => {
            let verb = match (util::str_arg(args, "button").unwrap_or("left"), args.get("count").and_then(Json::as_u64)) {
                (_, Some(2)) => "Double-click",
                (_, Some(3)) => "Triple-click",
                ("right", _) => "Right-click",
                ("middle", _) => "Middle-click",
                _ => "Click",
            };
            with(verb, place())
        },
        "move" => with("Point", place().map(|place| if place.starts_with("at ") { place } else { format!("at {place}") })),
        "drag" => {
            let to = match args.get("to") {
                Some(Json::String(spec)) => Some(element_label(spec)),
                Some(Json::Array(point)) if point.len() == 2 => {
                    Some(format!("{},{}", point[0].as_f64().unwrap_or(0.).round(), point[1].as_f64().unwrap_or(0.).round()))
                },
                _ => None,
            };
            let from = place().map(|from| from.trim_start_matches("at ").to_owned());
            match (from, to) {
                (Some(from), Some(to)) => format!("Drag {from} to {to}"),
                (from, _) => with("Drag", from),
            }
        },
        "scroll" => {
            let (dx, dy) = (args.get("dx").and_then(Json::as_i64).unwrap_or(0), args.get("dy").and_then(Json::as_i64).unwrap_or(0));
            let way = match (dy.signum(), dx.signum()) {
                (1, _) => "down",
                (-1, _) => "up",
                (_, 1) => "right",
                (_, -1) => "left",
                _ => "",
            };
            let verb = if way.is_empty() { "Scroll".to_owned() } else { format!("Scroll {way}") };
            match element {
                Some(element) => format!("{verb} in {element}"),
                None => verb,
            }
        },
        "type" => {
            let text = util::str_arg(args, "text").unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
            format!("Type “{}”", clip(&text, 40))
        },
        "key" => with("Press", Some(keys_label(util::str_arg(args, "keys").unwrap_or_default())).filter(|keys| !keys.is_empty())),
        "clipboard_get" => "Read the clipboard".into(),
        "clipboard_set" => "Set the clipboard".into(),
        other => other.to_owned(),
    }
}

/// The scale a capture of `w`×`h` pixels is shown at: whole up to 1568 px on
/// the long side and 1.15 megapixels, which models see without resizing.
#[cfg(any(windows, test))]
pub(crate) fn fit_scale(w: u32, h: u32) -> f64 {
    if w == 0 || h == 0 {
        return 1.0;
    }
    let long = 1568.0 / f64::from(w.max(h));
    let area = (1_150_000.0 / (f64::from(w) * f64::from(h))).sqrt();
    long.min(area).min(1.0)
}

/// `rgba` (`w`×`h`) as RGB at `scale` (≤ 1), each pixel the mean of the
/// source pixels it covers.
#[cfg(any(windows, test))]
pub(crate) fn downscale_rgb(w: u32, h: u32, rgba: &[u8], scale: f64) -> (u32, u32, Vec<u8>) {
    let (dw, dh) = (((f64::from(w) * scale).round() as u32).max(1), ((f64::from(h) * scale).round() as u32).max(1));
    let mut out = Vec::with_capacity(dw as usize * dh as usize * 3);
    if dw == w && dh == h {
        for pixel in rgba.as_chunks::<4>().0 {
            out.extend_from_slice(&pixel[..3]);
        }
        return (w, h, out);
    }
    let span = |d: u32, dn: u32, n: u32| {
        let start = (u64::from(d) * u64::from(n) / u64::from(dn)) as u32;
        let end = ((u64::from(d + 1) * u64::from(n)).div_ceil(u64::from(dn)) as u32).clamp(start + 1, n);
        (start, end)
    };
    let columns: Vec<(u32, u32)> = (0..dw).map(|dx| span(dx, dw, w)).collect();
    for dy in 0..dh {
        let (y0, y1) = span(dy, dh, h);
        for &(x0, x1) in &columns {
            let mut sum = [0u32; 3];
            for y in y0..y1 {
                let row = (y * w) as usize * 4;
                for x in x0..x1 {
                    let at = row + x as usize * 4;
                    for (channel, value) in sum.iter_mut().zip(&rgba[at..at + 3]) {
                        *channel += u32::from(*value);
                    }
                }
            }
            let count = (y1 - y0) * (x1 - x0);
            out.extend(sum.iter().map(|channel| (channel / count) as u8));
        }
    }
    (dw, dh, out)
}

/// A top-level window.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowInfo {
    pub id: isize,
    pub title: String,
    pub process: String,
    pub pid: u32,
    /// The visible frame, in physical screen pixels.
    pub bounds: Rect,
    pub visible: bool,
    pub minimized: bool,
    pub foreground: bool,
    /// One of dove's own windows.
    pub dove: bool,
}

/// A window id as `window` gives it: `65812`, `"65812"` or `"0x10114"`.
#[cfg(any(windows, test))]
pub(crate) fn window_id(value: &Json) -> Option<isize> {
    if let Some(id) = value.as_i64() {
        return isize::try_from(id).ok();
    }
    let text = value.as_str()?.trim().trim_start_matches('#');
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => isize::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

#[cfg(any(windows, test))]
fn process_stem(process: &str) -> &str {
    process.strip_suffix(".exe").or_else(|| process.strip_suffix(".EXE")).unwrap_or(process)
}

/// The window `query` names among `windows`: by id (any window, dove's too),
/// else the one visible window whose title (exactly, else in part) or
/// process name matches; dove's windows never match by text.
#[cfg(any(windows, test))]
pub(crate) fn match_window<'a>(query: &Json, windows: &'a [WindowInfo]) -> Result<&'a WindowInfo, String> {
    if let Some(id) = window_id(query) {
        return windows
            .iter()
            .find(|window| window.id == id)
            .ok_or_else(|| format!("No window {id}; list them with op `windows`."));
    }
    let text = query.as_str().map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return Err("Name the `window` to act on: its id from op `windows`, or text of its title.".into());
    }
    let needle = text.to_lowercase();
    let candidates: Vec<&WindowInfo> = windows.iter().filter(|window| window.visible && !window.title.is_empty()).collect();
    let tiers: [&dyn Fn(&WindowInfo) -> bool; 3] = [
        &|window| window.title.to_lowercase() == needle,
        &|window| window.title.to_lowercase().contains(&needle),
        &|window| process_stem(&window.process.to_lowercase()) == process_stem(&needle),
    ];
    for matches in tiers {
        let found: Vec<&WindowInfo> = candidates.iter().copied().filter(|window| matches(window)).collect();
        let (dove, others): (Vec<&WindowInfo>, Vec<&WindowInfo>) = found.into_iter().partition(|window| window.dove);
        match others.as_slice() {
            [one] => return Ok(one),
            [] if !dove.is_empty() => {
                return Err(format!(
                    "\"{}\" is dove's own window; to act on it pass its id ({}).",
                    dove[0].title, dove[0].id
                ));
            },
            [] => continue,
            many => {
                let list: Vec<String> = many.iter().take(8).map(|window| format!("{} \"{}\"", window.id, window.title)).collect();
                return Err(format!("\"{text}\" matches {} windows; pass one id: {}.", many.len(), list.join(", ")));
            },
        }
    }
    Err(format!("No visible window matches \"{text}\"; list them with op `windows`."))
}

/// The `windows` listing, front to back.
#[cfg(windows)]
pub(crate) fn format_windows(windows: &[WindowInfo], monitors: &[(Rect, bool)], all: bool) -> String {
    let mut out = String::from("Windows (front to back; id \"title\" process x,y w×h):\n");
    let mut shown = 0;
    for window in windows.iter().filter(|window| all || (window.visible && !window.title.is_empty())) {
        shown += 1;
        if shown > 80 {
            out.push_str("  … more; name one by title.\n");
            break;
        }
        let b = window.bounds;
        out.push_str(&format!("  {} \"{}\" {} {},{} {}×{}", window.id, window.title, window.process, b.x, b.y, b.w, b.h));
        for (flag, label) in [
            (window.foreground, " [focused]"),
            (window.minimized, " [minimized]"),
            (!window.visible, " [hidden]"),
            (window.dove, " [dove]"),
        ] {
            if flag {
                out.push_str(label);
            }
        }
        out.push('\n');
    }
    if shown == 0 {
        out.push_str("  (none)\n");
    }
    let monitors: Vec<String> = monitors
        .iter()
        .enumerate()
        .map(|(ix, (r, primary))| {
            format!("{}: {},{} {}×{}{}", ix + 1, r.x, r.y, r.w, r.h, if *primary { " (primary)" } else { "" })
        })
        .collect();
    out.push_str(&format!("Monitors: {}", monitors.join(" · ")));
    out
}

/// A UI Automation element read for `tree`, carrying `E` (the live element).
#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) struct Node<E> {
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

/// UI Automation control type ids (50000…) by name.
#[cfg(any(windows, test))]
pub(crate) fn role_name(control_type: i32) -> &'static str {
    const ROLES: [&str; 41] = [
        "Button", "Calendar", "CheckBox", "ComboBox", "Edit", "Hyperlink", "Image", "ListItem", "List", "Menu", "MenuBar",
        "MenuItem", "ProgressBar", "RadioButton", "ScrollBar", "Slider", "Spinner", "StatusBar", "Tab", "TabItem", "Text",
        "ToolBar", "ToolTip", "Tree", "TreeItem", "Custom", "Group", "Thumb", "DataGrid", "DataItem", "Document",
        "SplitButton", "Window", "Pane", "Header", "HeaderItem", "Table", "TitleBar", "Separator", "SemanticZoom", "AppBar",
    ];
    usize::try_from(control_type - 50000).ok().and_then(|ix| ROLES.get(ix)).copied().unwrap_or("Element")
}

#[cfg(any(windows, test))]
impl<E> Node<E> {
    /// A container with nothing to say: its children show in its place.
    fn transparent(&self) -> bool {
        self.name.is_empty()
            && self.value.is_none()
            && !self.focused
            && !self.focusable
            && matches!(self.role, "Pane" | "Group" | "Custom" | "Element")
    }
}

/// How `tree` maps screen pixels to the window's screenshot.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct View {
    pub origin: (i32, i32),
    pub scale: f64,
}

#[cfg(any(windows, test))]
impl View {
    pub fn image_rect(&self, r: Rect) -> (i64, i64, i64, i64) {
        let s = self.scale;
        (
            (f64::from(r.x - self.origin.0) * s).round() as i64,
            (f64::from(r.y - self.origin.1) * s).round() as i64,
            (f64::from(r.w) * s).round() as i64,
            (f64::from(r.h) * s).round() as i64,
        )
    }

    /// A point of the screenshot in screen pixels.
    pub fn screen_point(&self, x: f64, y: f64) -> (i32, i32) {
        (self.origin.0 + (x / self.scale).round() as i32, self.origin.1 + (y / self.scale).round() as i32)
    }
}

/// Limits of a rendered tree.
#[cfg(any(windows, test))]
pub(crate) struct TreeLimits {
    pub depth: usize,
    pub lines: usize,
    pub value_chars: usize,
}

/// `root` as indented lines, `Role "name" eN = "value" @x,y w×h flags`, in
/// the coordinates of the window's screenshot. `id` names each element shown.
#[cfg(any(windows, test))]
pub(crate) fn render_tree<E>(root: &Node<E>, view: View, limits: &TreeLimits, id: &mut dyn FnMut(&E) -> u32) -> String {
    let mut out = String::new();
    let mut lines = 0usize;
    let mut hidden = 0usize;
    fn walk<E>(
        node: &Node<E>,
        depth: usize,
        level: usize,
        root: bool,
        view: View,
        limits: &TreeLimits,
        id: &mut dyn FnMut(&E) -> u32,
        out: &mut String,
        lines: &mut usize,
        hidden: &mut usize,
    ) {
        let shown = root || !node.transparent();
        let mut child_level = level;
        if shown {
            if *lines >= limits.lines {
                *hidden += 1 + count(&node.children);
                return;
            }
            *lines += 1;
            child_level = level + 1;
            out.push_str(&"  ".repeat(level));
            out.push_str(node.role);
            if !node.name.is_empty() {
                let (name, _) = util::truncate_chars(&node.name, 80);
                out.push_str(&format!(" \"{}\"", name.replace('\n', " ")));
            }
            out.push_str(&format!(" e{}", id(&node.element)));
            if node.password {
                out.push_str(" = (password)");
            } else if let Some(value) = node.value.as_deref() {
                let (cut, truncated) = util::truncate_chars(value, limits.value_chars);
                let cut = cut.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "").replace('"', "\\\"");
                let more = if truncated { format!(" ({} chars)", value.chars().count()) } else { String::new() };
                out.push_str(&format!(" = \"{cut}\"{more}"));
            }
            if !node.rect.is_empty() {
                let (x, y, w, h) = view.image_rect(node.rect);
                out.push_str(&format!(" @{x},{y} {w}×{h}"));
            }
            for (flag, label) in [
                (node.focused, " focused"),
                (!node.enabled, " disabled"),
                (node.toggled == Some(true), " checked"),
                (node.toggled == Some(false), " unchecked"),
            ] {
                if flag {
                    out.push_str(label);
                }
            }
            out.push('\n');
        }
        if depth + 1 >= limits.depth && !node.children.is_empty() {
            if shown {
                out.push_str(&format!("{}… {} more inside\n", "  ".repeat(child_level), count(&node.children)));
            }
            return;
        }
        for child in &node.children {
            walk(child, depth + 1, child_level, false, view, limits, id, out, lines, hidden);
        }
    }
    fn count<E>(nodes: &[Node<E>]) -> usize {
        nodes.iter().map(|node| 1 + count(&node.children)).sum()
    }
    walk(root, 0, 0, true, view, limits, id, &mut out, &mut lines, &mut hidden);
    if hidden > 0 {
        out.push_str(&format!("… {hidden} more elements not shown; pass `element` to read a part of the tree.\n"));
    }
    out
}

/// The element named `name` (and `role`) under `root`: the one exact
/// (case-insensitive) match, else the one partial match.
#[cfg(any(windows, test))]
pub(crate) fn find_by_name<'a, E>(root: &'a Node<E>, name: &str, role: Option<&str>) -> Result<&'a Node<E>, String> {
    fn collect<'a, E>(node: &'a Node<E>, into: &mut Vec<&'a Node<E>>) {
        into.push(node);
        for child in &node.children {
            collect(child, into);
        }
    }
    let mut all = Vec::new();
    collect(root, &mut all);
    let needle = name.trim().to_lowercase();
    let role_ok = |node: &Node<E>| role.is_none_or(|role| node.role.eq_ignore_ascii_case(role.trim()));
    let exact: Vec<&Node<E>> = all.iter().copied().filter(|node| role_ok(node) && node.name.to_lowercase() == needle).collect();
    let found = if exact.is_empty() {
        all.iter()
            .copied()
            .filter(|node| role_ok(node) && !needle.is_empty() && node.name.to_lowercase().contains(&needle))
            .collect()
    } else {
        exact
    };
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "No element named \"{name}\"{} in that window; read op `tree` for ids.",
            role.map(|role| format!(" ({role})")).unwrap_or_default()
        )),
        many => {
            let list: Vec<String> = many.iter().take(6).map(|node| format!("{} \"{}\"", node.role, node.name)).collect();
            Err(format!(
                "\"{name}\" matches {} elements ({}); pass `role`, or an id from op `tree`.",
                many.len(),
                list.join(", ")
            ))
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: isize, title: &str, process: &str, dove: bool) -> WindowInfo {
        WindowInfo {
            id,
            title: title.into(),
            process: process.into(),
            pid: 1,
            bounds: Rect { x: 0, y: 0, w: 100, h: 100 },
            visible: true,
            minimized: false,
            foreground: false,
            dove,
        }
    }

    #[test]
    fn windows_match_by_id_title_then_process_and_dove_only_by_id() {
        let windows = [
            window(10, "notes.txt - Notepad", "Notepad.exe", false),
            window(11, "Notepad", "Notepad.exe", false),
            window(12, "dove — main.rs", "dove.exe", true),
            window(13, "Calculator", "CalculatorApp.exe", false),
        ];
        assert_eq!(match_window(&json!(12), &windows).unwrap().id, 12);
        assert_eq!(match_window(&json!("0xd"), &windows).unwrap().id, 13);
        assert_eq!(match_window(&json!("11"), &windows).unwrap().id, 11);
        assert_eq!(match_window(&json!("notepad"), &windows).unwrap().id, 11, "an exact title wins");
        assert_eq!(match_window(&json!("notes"), &windows).unwrap().id, 10);
        assert_eq!(match_window(&json!("calculatorapp"), &windows).unwrap().id, 13);
        assert!(match_window(&json!("dove"), &windows).unwrap_err().contains("pass its id (12)"));
        assert!(match_window(&json!("e"), &windows).unwrap_err().contains("matches 2 windows"));
        assert!(match_window(&json!("paint"), &windows).unwrap_err().contains("No visible window"));
        assert!(match_window(&json!(99), &windows).unwrap_err().contains("No window 99"));
        assert!(match_window(&json!(""), &windows).is_err());
    }

    #[test]
    fn captures_fit_what_models_see_unscaled() {
        assert_eq!(fit_scale(800, 600), 1.0);
        let s = fit_scale(1920, 1080);
        assert!((1920.0 * s * 1080.0 * s) <= 1_150_001.0 && s < 1.0);
        let s = fit_scale(4000, 300);
        assert!((4000.0 * s).round() <= 1568.0);
    }

    #[test]
    fn downscaling_averages_the_pixels_covered() {
        // 2×2 → 1×1: the mean of black, white, red and blue.
        let rgba = [0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 255, 0, 0, 255, 255];
        assert_eq!(downscale_rgb(2, 2, &rgba, 0.5), (1, 1, vec![127, 63, 127]));
        assert_eq!(downscale_rgb(2, 1, &rgba[..8], 1.0), (2, 1, vec![0, 0, 0, 255, 255, 255]));
        let (w, h, rgb) = downscale_rgb(1000, 10, &vec![200; 1000 * 10 * 4], 0.333);
        assert_eq!((w, h), (333, 3));
        assert!(rgb.iter().all(|&v| v == 200));
    }

    fn node(role: &'static str, name: &str, rect: Rect, children: Vec<Node<u32>>, element: u32) -> Node<u32> {
        Node {
            role,
            name: name.into(),
            value: None,
            rect,
            focused: false,
            enabled: true,
            password: false,
            toggled: None,
            focusable: false,
            children,
            element,
        }
    }

    #[test]
    fn trees_render_compactly_in_screenshot_pixels() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        let mut edit = node("Edit", "Text editor", r(110, 140, 400, 200), Vec::new(), 3);
        edit.value = Some("hello \"world\"\nline 2".into());
        edit.focused = true;
        let mut password = node("Edit", "Password", r(110, 360, 200, 20), Vec::new(), 5);
        password.password = true;
        password.value = Some("secret".into());
        let mut check = node("CheckBox", "Wrap", r(110, 400, 60, 20), Vec::new(), 6);
        check.toggled = Some(true);
        let pane = node("Pane", "", r(100, 130, 500, 400), vec![edit, password, check], 2);
        let root = node("Window", "Untitled - Notepad", r(100, 100, 600, 500), vec![pane], 1);
        let view = View { origin: (100, 100), scale: 0.5 };
        let limits = TreeLimits { depth: 30, lines: 100, value_chars: 120 };
        let mut ids = Vec::new();
        let text = render_tree(&root, view, &limits, &mut |e| {
            ids.push(*e);
            *e + 10
        });
        assert_eq!(
            text,
            "Window \"Untitled - Notepad\" e11 @0,0 300×250\n\
             \x20 Edit \"Text editor\" e13 = \"hello \\\"world\\\"\\nline 2\" @5,20 200×100 focused\n\
             \x20 Edit \"Password\" e15 = (password) @5,130 100×10\n\
             \x20 CheckBox \"Wrap\" e16 @5,150 30×10 checked\n"
        );
        assert_eq!(ids, [1, 3, 5, 6], "the empty pane takes no id");
        let short = render_tree(&root, view, &TreeLimits { depth: 30, lines: 2, value_chars: 3 }, &mut |e| *e);
        assert!(short.contains("= \"hel…\" (20 chars)"));
        assert!(short.ends_with("… 2 more elements not shown; pass `element` to read a part of the tree.\n"));
        let shallow = render_tree(&root, view, &TreeLimits { depth: 1, lines: 100, value_chars: 3 }, &mut |e| *e);
        assert_eq!(shallow.lines().nth(1), Some("  … 4 more inside"));
        assert_eq!(view.screen_point(5.0, 20.0), (110, 140));
    }

    #[test]
    fn elements_are_found_by_name_and_role() {
        let r = Rect::default();
        let root = node(
            "Window",
            "App",
            r,
            vec![node("Button", "Save", r, Vec::new(), 2), node("MenuItem", "Save as…", r, Vec::new(), 3), node("Button", "Close", r, Vec::new(), 4)],
            1,
        );
        assert_eq!(find_by_name(&root, "save", None).unwrap().element, 2, "exact beats partial");
        assert_eq!(find_by_name(&root, "save as", None).unwrap().element, 3);
        assert_eq!(find_by_name(&root, "Save", Some("menuitem")).unwrap().element, 3);
        assert!(find_by_name(&root, "s", None).unwrap_err().contains("matches 3 elements"));
        assert!(find_by_name(&root, "Open", None).unwrap_err().contains("No element named"));
        assert_eq!(role_name(50000), "Button");
        assert_eq!(role_name(50040), "AppBar");
        assert_eq!(role_name(1), "Element");
    }

    #[test]
    fn reads_are_read_tier_and_shared_the_rest_exec_and_exclusive() {
        let tool = ComputerTool::new();
        for op in ["windows", "screenshot", "tree"] {
            assert_eq!(tool.tier(&json!({ "op": op })).tier, Tier::Read);
            assert_eq!(tool.concurrency(&json!({ "op": op })), Concurrency::Shared);
        }
        for op in ["focus", "click", "move", "drag", "scroll", "type", "key", "clipboard_get", "clipboard_set", "bogus"] {
            assert_eq!(tool.tier(&json!({ "op": op })).tier, Tier::Exec, "{op}");
            assert_eq!(tool.concurrency(&json!({ "op": op })), Concurrency::Exclusive);
        }
        assert_eq!(tool.tier(&json!({})).tier, Tier::Exec);
    }

    #[test]
    fn a_plan_keeps_its_first_steps_tidied() {
        assert!(plan_arg(&json!({ "op": "click" })).is_empty());
        assert!(plan_arg(&json!({ "plan": "Click Save" })).is_empty(), "a plan is a list");
        let plan = plan_arg(&json!({ "plan": ["  Click  in the\ntext area ", "", 3, "Type “Hello”"] }));
        assert_eq!(plan, ["Click in the text area", "Type “Hello”"]);
        let long = plan_arg(&json!({ "plan": vec!["x".repeat(100); 12] }));
        assert_eq!(long.len(), PLAN_STEPS);
        assert_eq!(long[0].chars().count(), STEP_CHARS);
        assert!(long[0].ends_with('…'));
    }

    #[test]
    fn steps_say_what_an_op_does() {
        let step = |args: Json| step_of(args["op"].as_str().unwrap(), &args);
        assert_eq!(step(json!({ "op": "click", "element": "Save" })), "Click “Save”");
        assert_eq!(step(json!({ "op": "click", "element": "e12", "count": 2 })), "Double-click element e12");
        assert_eq!(step(json!({ "op": "click", "x": 10.4, "y": 20, "button": "right" })), "Right-click at 10,20");
        assert_eq!(step(json!({ "op": "click" })), "Click");
        assert_eq!(step(json!({ "op": "focus" })), "Focus the window");
        assert_eq!(step(json!({ "op": "move", "element": "Help" })), "Point at “Help”");
        assert_eq!(step(json!({ "op": "drag", "x": 1, "y": 2, "to": [30, 40] })), "Drag 1,2 to 30,40");
        assert_eq!(step(json!({ "op": "drag", "element": "Card", "to": "Done" })), "Drag “Card” to “Done”");
        assert_eq!(step(json!({ "op": "scroll", "dy": 3 })), "Scroll down");
        assert_eq!(step(json!({ "op": "scroll", "dx": -1, "element": "List" })), "Scroll left in “List”");
        assert_eq!(step(json!({ "op": "type", "text": "Hello from\nFlock" })), "Type “Hello from Flock”");
        assert_eq!(step(json!({ "op": "type", "text": "y".repeat(60) })), format!("Type “{}…”", "y".repeat(39)));
        assert_eq!(step(json!({ "op": "key", "keys": "ctrl+s" })), "Press Ctrl+S");
        assert_eq!(step(json!({ "op": "key", "keys": "alt+f enter tab*3" })), "Press Alt+F Enter Tab ×3");
        assert_eq!(step(json!({ "op": "clipboard_set", "text": "x" })), "Set the clipboard");
    }
}
