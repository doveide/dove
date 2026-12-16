//! The automation protocol: one JSON object per line in each direction.
//!
//! A request names its command in `cmd` and may carry an `id`, echoed in the
//! response: `{"id":1,"cmd":"key","keys":"ctrl-p"}`, and a `window`. Without
//! one (or with `"main"`) it goes to the project window in front, the one
//! `state` describes and `screenshot` captures; a number picks a project
//! window by its place in `state`'s `windows` (in the order they opened,
//! from 0); `"dock"` sends it to the desktop dock's window, `"heads_up"`,
//! `"drive_bar"`, `"drive_outline"` and `"drive_steps"` to the windows
//! shown while an agent drives input (`crate::driving`). A response is
//! `{"id":1,"ok":true,…}` or `{"id":1,"ok":false,"error":"…"}`.

use std::path::PathBuf;

use gpui_kit::{Keystroke, Modifiers, OperatingSystem};
#[cfg(automation)]
use gpui_kit::{MouseButton, NavigationDirection};
use serde::Deserialize;
use serde_json::{Map, Value};

/// One request: its command, the window it is for and the `id` to echo.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub id: Option<Value>,
    pub window: Target,
    pub command: Command,
}

/// The window a request drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Target {
    /// The project window in front: the one the user last worked in.
    #[default]
    Main,
    /// A project window by its place among them, in the order they opened.
    Project(usize),
    /// The desktop dock's window, while it is open.
    Dock,
    /// The computer tool's heads-up, while it shows.
    HeadsUp,
    /// The bar, outline and step list shown while an agent drives input.
    DriveBar,
    DriveOutline,
    DriveSteps,
}

/// What a request asks dove to do. Positions are window coordinates in
/// logical pixels, from the top left of the client area.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Keystrokes in GPUI syntax, sequences separated by spaces: `"ctrl-k ctrl-s"`.
    Key {
        keys: String,
    },
    /// Text typed one character at a time (key down, then the input handler).
    Type {
        text: String,
    },
    Click {
        x: f32,
        y: f32,
        #[serde(default)]
        button: Button,
        #[serde(default = "one")]
        count: usize,
        /// Held modifiers, `"ctrl-shift"`.
        #[serde(default)]
        modifiers: String,
    },
    Move {
        x: f32,
        y: f32,
        #[serde(default)]
        modifiers: String,
    },
    Drag {
        from: Point,
        to: Point,
        /// Mouse moves between `from` and `to`, each followed by a frame.
        #[serde(default = "drag_steps")]
        steps: u32,
        #[serde(default)]
        button: Button,
        #[serde(default)]
        modifiers: String,
        /// Keep the button down at `to` (no release), so the next requests
        /// see the drag in progress; `release` ends it.
        #[serde(default)]
        hold: bool,
    },
    /// The button let go at (`x`, `y`), ending a `drag` with `hold`.
    Release {
        x: f32,
        y: f32,
        #[serde(default)]
        button: Button,
    },
    /// A mouse wheel turn at (`x`, `y`): `dy` lines, positive scrolls down
    /// (toward the end), `dx` lines, positive scrolls right.
    Scroll {
        x: f32,
        y: f32,
        #[serde(default)]
        dx: f32,
        #[serde(default)]
        dy: f32,
        #[serde(default)]
        modifiers: String,
    },
    /// A registered action by name (`dove::OpenSettings`), with its JSON data
    /// when it takes any, dispatched on the focused element.
    Action {
        name: String,
        #[serde(default)]
        data: Option<Value>,
    },
    /// Files dropped at (`x`, `y`), as from the file manager: dragged over
    /// the window to there, then released.
    Drop {
        x: f32,
        y: f32,
        paths: Vec<PathBuf>,
    },
    /// The window as a PNG at `path` (relative paths: dove's working directory).
    Screenshot {
        path: PathBuf,
    },
    /// Sample the window `fps` times a second for `seconds` (or until
    /// `record_stop`) into `dir` as `frame-NNNNN.png`, a frame that didn't
    /// change written once, and `frames.json`: when each sample was taken
    /// (ms after the start) and which file has it. With `others`, dove's
    /// other windows too (the driving windows: heads-up, bar, outline,
    /// steps), each into `w<hwnd>/` with its alpha and its place on screen
    /// per frame (none, `null`, from when it closed or hid). Blocks its
    /// connection while it runs: drive the window over another one.
    Record {
        dir: PathBuf,
        #[serde(default = "thirty")]
        fps: f64,
        seconds: f64,
        #[serde(default)]
        others: bool,
    },
    /// End the `record` running on another connection now.
    RecordStop,
    State,
    /// Counters, read without drawing: live entities, and per window the
    /// frames drawn and presented and the input events dispatched since it
    /// opened, how long the draws and presents since the previous `stats`
    /// took (`draw_us`, `present_us`: count, median, 95th percentile and
    /// longest, in microseconds), and what started the frames since then
    /// (`frame_sources`: the notifying view's type or the kind of request,
    /// the source line, and how many frames).
    Stats,
    /// Tell the main window it is (or isn't) the active window, as the
    /// platform would, without taking the foreground: a parked test window
    /// can then show and blink its caret.
    Active {
        active: bool,
    },
    /// Resize the window's client area to `width` × `height` logical
    /// pixels, as dragging its edge would: a screenshot then has a known
    /// size (design reviews compare it with the design at the same size).
    Resize {
        width: f32,
        height: f32,
    },
    Wait {
        ms: u64,
    },
    /// Panic on the UI thread, in a GPUI task, as a bug would: tests the
    /// crash log (src/crash.rs). dove closes.
    Panic,
    Quit,
}

fn one() -> usize {
    1
}

fn thirty() -> f64 {
    30.
}

fn drag_steps() -> u32 {
    10
}

/// A position, `{"x":10,"y":20}` or `[10, 20]`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Point {
    Object { x: f32, y: f32 },
    Pair(f32, f32),
}

#[cfg(automation)]
impl Point {
    pub fn xy(self) -> (f32, f32) {
        match self {
            Self::Object { x, y } | Self::Pair(x, y) => (x, y),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[cfg(automation)]
impl Button {
    pub fn to_gpui(self) -> MouseButton {
        match self {
            Self::Left => MouseButton::Left,
            Self::Right => MouseButton::Right,
            Self::Middle => MouseButton::Middle,
            Self::Back => MouseButton::Navigate(NavigationDirection::Back),
            Self::Forward => MouseButton::Navigate(NavigationDirection::Forward),
        }
    }
}

/// Parse one request line.
pub fn parse_request(line: &str) -> Result<Request, String> {
    let value: Value = serde_json::from_str(line).map_err(|error| format!("invalid JSON: {error}"))?;
    let Value::Object(mut object) = value else {
        return Err("a request is a JSON object with a \"cmd\"".into());
    };
    let id = object.remove("id");
    let window = match object.remove("window") {
        None => Target::Main,
        Some(Value::String(name)) => match name.as_str() {
            "main" => Target::Main,
            "dock" => Target::Dock,
            "heads_up" => Target::HeadsUp,
            "drive_bar" => Target::DriveBar,
            "drive_outline" => Target::DriveOutline,
            "drive_steps" => Target::DriveSteps,
            _ => {
                return Err(format!(
                    "unknown window \"{name}\": main, dock, heads_up, drive_bar, drive_outline, drive_steps or a project window's number"
                ));
            }
        },
        Some(Value::Number(number)) => match number.as_u64().and_then(|n| usize::try_from(n).ok()) {
            Some(n) => Target::Project(n),
            None => return Err(format!("unknown window {number}: a project window's number counts from 0")),
        },
        Some(other) => return Err(format!("unknown window {other}: a name such as \"main\" or \"dock\", or a project window's number")),
    };
    let command = serde_json::from_value(Value::Object(object)).map_err(|error| error.to_string())?;
    Ok(Request { id, window, command })
}

/// The response line for `result` (an object's fields join `ok`).
pub fn response(id: Option<&Value>, result: Result<Value, String>) -> String {
    let mut object = Map::new();
    if let Some(id) = id {
        object.insert("id".into(), id.clone());
    }
    match result {
        Ok(Value::Object(fields)) => {
            object.insert("ok".into(), Value::Bool(true));
            object.extend(fields);
        }
        Ok(Value::Null) => {
            object.insert("ok".into(), Value::Bool(true));
        }
        Ok(value) => {
            object.insert("ok".into(), Value::Bool(true));
            object.insert("result".into(), value);
        }
        Err(error) => {
            object.insert("ok".into(), Value::Bool(false));
            object.insert("error".into(), Value::String(error));
        }
    }
    Value::Object(object).to_string()
}

/// Keystrokes in GPUI syntax separated by whitespace: `"ctrl-k ctrl-s"`.
pub fn parse_keys(keys: &str, os: OperatingSystem) -> Result<Vec<Keystroke>, String> {
    let strokes = keys
        .split_whitespace()
        .map(|source| Keystroke::parse_with_os(source, os).map_err(|error| format!("{source:?}: {error}")))
        .collect::<Result<Vec<_>, _>>()?;
    if strokes.is_empty() {
        return Err("no keys".into());
    }
    Ok(strokes)
}

/// Held modifiers, `"ctrl-shift"` (also `alt`, `win`/`cmd`/`super`, `fn`).
pub fn parse_modifiers(source: &str) -> Result<Modifiers, String> {
    let mut modifiers = Modifiers::none();
    for part in source.split(['-', '+', ' ']).filter(|part| !part.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers.control = true,
            "alt" | "option" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            "win" | "cmd" | "super" | "platform" | "meta" => modifiers.platform = true,
            "fn" | "function" => modifiers.function = true,
            other => return Err(format!("unknown modifier {other:?}")),
        }
    }
    Ok(modifiers)
}

/// The keystroke typing `c` produces: its key, Shift for capitals, and the
/// character for the input handler. `None` for a lone `\r` (`\r\n` types
/// one Enter).
pub fn char_keystroke(c: char) -> Option<Keystroke> {
    let (key, shift, key_char) = match c {
        '\r' => return None,
        '\n' => ("enter".to_owned(), false, None),
        '\t' => ("tab".to_owned(), false, None),
        ' ' => ("space".to_owned(), false, None),
        c if c.is_ascii_uppercase() => (c.to_ascii_lowercase().to_string(), true, Some(c.to_string())),
        c => (c.to_string(), false, Some(c.to_string())),
    };
    let modifiers = Modifiers { shift, ..Modifiers::none() };
    Some(Keystroke { modifiers, key, key_char })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn parses_every_command() {
        let parse = |line: &str| parse_request(line).unwrap().command;
        assert_eq!(parse(r#"{"cmd":"key","keys":"ctrl-p"}"#), Command::Key { keys: "ctrl-p".into() });
        assert_eq!(parse(r#"{"cmd":"type","text":"hi"}"#), Command::Type { text: "hi".into() });
        assert_eq!(
            parse(r#"{"cmd":"click","x":10,"y":20.5}"#),
            Command::Click { x: 10., y: 20.5, button: Button::Left, count: 1, modifiers: String::new() }
        );
        assert_eq!(
            parse(r#"{"cmd":"click","x":1,"y":2,"button":"right","count":2,"modifiers":"ctrl"}"#),
            Command::Click { x: 1., y: 2., button: Button::Right, count: 2, modifiers: "ctrl".into() }
        );
        assert_eq!(parse(r#"{"cmd":"move","x":3,"y":4}"#), Command::Move { x: 3., y: 4., modifiers: String::new() });
        assert_eq!(
            parse(r#"{"cmd":"drag","from":{"x":1,"y":2},"to":[3,4]}"#),
            Command::Drag {
                from: Point::Object { x: 1., y: 2. },
                to: Point::Pair(3., 4.),
                steps: 10,
                button: Button::Left,
                modifiers: String::new(),
                hold: false,
            }
        );
        assert_eq!(
            parse(r#"{"cmd":"scroll","x":5,"y":6,"dy":3}"#),
            Command::Scroll { x: 5., y: 6., dx: 0., dy: 3., modifiers: String::new() }
        );
        assert_eq!(
            parse(r#"{"cmd":"action","name":"dove::OpenSettings"}"#),
            Command::Action { name: "dove::OpenSettings".into(), data: None }
        );
        assert_eq!(parse(r#"{"cmd":"screenshot","path":"C:/tmp/a.png"}"#), Command::Screenshot { path: "C:/tmp/a.png".into() });
        assert_eq!(
            parse(r#"{"cmd":"record","dir":"C:/tmp/frames","seconds":8}"#),
            Command::Record { dir: "C:/tmp/frames".into(), fps: 30., seconds: 8., others: false }
        );
        assert_eq!(
            parse(r#"{"cmd":"record","dir":"C:/tmp/frames","seconds":8,"others":true}"#),
            Command::Record { dir: "C:/tmp/frames".into(), fps: 30., seconds: 8., others: true }
        );
        assert_eq!(parse(r#"{"cmd":"record_stop"}"#), Command::RecordStop);
        assert_eq!(parse(r#"{"cmd":"state"}"#), Command::State);
        assert_eq!(parse(r#"{"cmd":"stats"}"#), Command::Stats);
        assert_eq!(parse(r#"{"cmd":"active","active":true}"#), Command::Active { active: true });
        assert_eq!(parse(r#"{"cmd":"resize","width":1440,"height":900}"#), Command::Resize { width: 1440., height: 900. });
        assert_eq!(parse(r#"{"cmd":"wait","ms":250}"#), Command::Wait { ms: 250 });
        assert_eq!(
            parse(r#"{"cmd":"drop","x":7,"y":8,"paths":["C:/a.png","b.md"]}"#),
            Command::Drop { x: 7., y: 8., paths: vec!["C:/a.png".into(), "b.md".into()] }
        );
        assert_eq!(parse(r#"{"cmd":"panic"}"#), Command::Panic);
        assert_eq!(parse(r#"{"cmd":"quit"}"#), Command::Quit);
    }

    #[test]
    fn keeps_the_id_and_rejects_bad_requests() {
        let request = parse_request(r#"{"id":7,"cmd":"state"}"#).unwrap();
        assert_eq!(request.id, Some(json!(7)));
        assert_eq!(request.window, Target::Main);
        assert_eq!(parse_request(r#"{"cmd":"state","window":"dock"}"#).unwrap().window, Target::Dock);
        assert_eq!(parse_request(r#"{"cmd":"state","window":"heads_up"}"#).unwrap().window, Target::HeadsUp);
        assert_eq!(parse_request(r#"{"cmd":"state","window":"drive_steps"}"#).unwrap().window, Target::DriveSteps);
        assert_eq!(parse_request(r#"{"cmd":"screenshot","path":"a.png","window":1}"#).unwrap().window, Target::Project(1));
        assert!(parse_request(r#"{"cmd":"state","window":-1}"#).is_err());
        assert!(parse_request(r#"{"cmd":"state","window":"side"}"#).is_err());
        assert!(parse_request("not json").unwrap_err().starts_with("invalid JSON"));
        assert!(parse_request("[1]").is_err());
        assert!(parse_request(r#"{"cmd":"fly"}"#).is_err());
        assert!(parse_request(r#"{"cmd":"key"}"#).is_err());
        assert!(parse_request(r#"{"cmd":"key","keys":"a","extra":1}"#).is_err());
    }

    #[test]
    fn formats_responses() {
        let id = json!("a");
        assert_eq!(response(Some(&id), Ok(Value::Null)), r#"{"id":"a","ok":true}"#);
        assert_eq!(response(None, Ok(json!({"handled": true}))), r#"{"ok":true,"handled":true}"#);
        assert_eq!(response(None, Err("no".into())), r#"{"ok":false,"error":"no"}"#);
    }

    #[test]
    fn parses_keys_and_modifiers() {
        let keys = parse_keys("ctrl-p  ctrl-shift-k enter", OperatingSystem::Windows).unwrap();
        assert_eq!(keys.len(), 3);
        assert!(keys[0].modifiers.control && keys[0].key == "p");
        assert!(keys[1].modifiers.control && keys[1].modifiers.shift && keys[1].key == "k");
        assert_eq!(keys[2].key, "enter");
        assert!(parse_keys("  ", OperatingSystem::Windows).is_err());

        let modifiers = parse_modifiers("ctrl-Shift").unwrap();
        assert!(modifiers.control && modifiers.shift && !modifiers.alt);
        assert_eq!(parse_modifiers("").unwrap(), Modifiers::none());
        assert!(parse_modifiers("hyper").is_err());
    }

    #[test]
    fn types_characters() {
        let a = char_keystroke('A').unwrap();
        assert_eq!((a.key.as_str(), a.modifiers.shift, a.key_char.as_deref()), ("a", true, Some("A")));
        let e = char_keystroke('é').unwrap();
        assert_eq!((e.key.as_str(), e.key_char.as_deref()), ("é", Some("é")));
        assert_eq!(char_keystroke('\n').unwrap().key, "enter");
        assert_eq!(char_keystroke(' ').unwrap().key, "space");
        assert!(char_keystroke('\r').is_none());
    }
}
