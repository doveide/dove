//! Keys as the model writes them (`Enter`, `Control+a`, `Shift+Tab`,
//! several separated by spaces) as DevTools key events.

use dove_llm::Json;
use serde_json::json;

const ALT: u32 = 1;
const CONTROL: u32 = 2;
const META: u32 = 4;
const SHIFT: u32 = 8;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Key {
    key: String,
    code: String,
    key_code: u32,
    text: Option<String>,
    /// The modifier bit this key is (0 for others).
    modifier: u32,
}

/// One key with the modifiers held for it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Chord {
    modifiers: Vec<Key>,
    key: Key,
}

fn key(key: &str, code: &str, key_code: u32, text: Option<&str>) -> Key {
    Key { key: key.into(), code: code.into(), key_code, text: text.map(str::to_owned), modifier: 0 }
}

fn modifier(name: &str) -> Option<Key> {
    let (key_name, code, key_code, bit) = match name.to_ascii_lowercase().as_str() {
        "control" | "ctrl" => ("Control", "ControlLeft", 17, CONTROL),
        "shift" => ("Shift", "ShiftLeft", 16, SHIFT),
        "alt" | "option" => ("Alt", "AltLeft", 18, ALT),
        "meta" | "cmd" | "command" | "win" => ("Meta", "MetaLeft", 91, META),
        _ => return None,
    };
    Some(Key { modifier: bit, ..key(key_name, code, key_code, None) })
}

fn named(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    let found = match lower.as_str() {
        "enter" | "return" => key("Enter", "Enter", 13, Some("\r")),
        "tab" => key("Tab", "Tab", 9, None),
        "escape" | "esc" => key("Escape", "Escape", 27, None),
        "backspace" => key("Backspace", "Backspace", 8, None),
        "delete" | "del" => key("Delete", "Delete", 46, None),
        "space" => key(" ", "Space", 32, Some(" ")),
        "arrowup" | "up" => key("ArrowUp", "ArrowUp", 38, None),
        "arrowdown" | "down" => key("ArrowDown", "ArrowDown", 40, None),
        "arrowleft" | "left" => key("ArrowLeft", "ArrowLeft", 37, None),
        "arrowright" | "right" => key("ArrowRight", "ArrowRight", 39, None),
        "home" => key("Home", "Home", 36, None),
        "end" => key("End", "End", 35, None),
        "pageup" => key("PageUp", "PageUp", 33, None),
        "pagedown" => key("PageDown", "PageDown", 34, None),
        "insert" => key("Insert", "Insert", 45, None),
        _ => {
            let number: u32 = lower.strip_prefix('f')?.parse().ok().filter(|n| (1..=12).contains(n))?;
            let name = format!("F{number}");
            key(&name, &name, 111 + number, None)
        }
    };
    Some(found)
}

fn char_key(c: char) -> Key {
    let text = c.to_string();
    let (code, key_code) = match c {
        'a'..='z' | 'A'..='Z' => (format!("Key{}", c.to_ascii_uppercase()), c.to_ascii_uppercase() as u32),
        '0'..='9' => (format!("Digit{c}"), c as u32),
        _ => {
            let (code, key_code) = match c {
                '.' => ("Period", 190),
                ',' => ("Comma", 188),
                '/' => ("Slash", 191),
                '-' => ("Minus", 189),
                '=' => ("Equal", 187),
                ';' => ("Semicolon", 186),
                '\'' => ("Quote", 222),
                '[' => ("BracketLeft", 219),
                ']' => ("BracketRight", 221),
                '\\' => ("Backslash", 220),
                '`' => ("Backquote", 192),
                _ => ("", 0),
            };
            (code.to_owned(), key_code)
        }
    };
    Key { key: text.clone(), code, key_code, text: Some(text), modifier: 0 }
}

/// `spec` as chords, in order.
pub(super) fn parse(spec: &str) -> Result<Vec<Chord>, String> {
    let chords = spec.split_whitespace().map(parse_chord).collect::<Result<Vec<_>, _>>()?;
    if chords.is_empty() {
        return Err("key is empty; give a key like Enter, Tab or Control+a.".into());
    }
    Ok(chords)
}

fn parse_chord(token: &str) -> Result<Chord, String> {
    let (held, last) = if token == "+" {
        ("", "+")
    } else if let Some(held) = token.strip_suffix("++") {
        (held, "+")
    } else {
        token.rsplit_once('+').unwrap_or(("", token))
    };
    let mut modifiers = Vec::new();
    for name in held.split('+').filter(|name| !name.is_empty()) {
        modifiers.push(
            modifier(name)
                .ok_or_else(|| format!("Unknown modifier {name:?} in {token:?}; use Control, Shift, Alt or Meta."))?,
        );
    }
    let mut key = match named(last).or_else(|| modifier(last)) {
        Some(key) => key,
        None => {
            let mut chars = last.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => char_key(c),
                _ => {
                    return Err(format!(
                        "Unknown key {last:?}; use a name like Enter, Tab, Escape, Backspace, ArrowDown, PageDown, F5, Space, or one character."
                    ));
                }
            }
        }
    };
    if modifiers.iter().any(|held| held.modifier == SHIFT) && key.text.is_some() && key.key.len() == 1 {
        key.key = key.key.to_uppercase();
        key.text = Some(key.key.clone());
    }
    Ok(Chord { modifiers, key })
}

fn event(kind: &str, key: &Key, modifiers: u32, text: Option<&str>) -> Json {
    let mut event = json!({
        "type": kind,
        "key": key.key,
        "code": key.code,
        "windowsVirtualKeyCode": key.key_code,
        "nativeVirtualKeyCode": key.key_code,
        "modifiers": modifiers,
    });
    if let Some(text) = text {
        event["text"] = json!(text);
        event["unmodifiedText"] = json!(text);
    }
    event
}

/// The `Input.dispatchKeyEvent` parameters for `chord`: modifiers down,
/// the key down and up, modifiers up.
pub(super) fn events(chord: &Chord) -> Vec<Json> {
    let all: u32 = chord.modifiers.iter().map(|held| held.modifier).fold(0, |mask, bit| mask | bit);
    let mut events = Vec::new();
    let mut mask = 0;
    for held in &chord.modifiers {
        mask |= held.modifier;
        events.push(event("rawKeyDown", held, mask, None));
    }
    // A shortcut (Control, Alt, Meta) types nothing.
    let text = chord.key.text.as_deref().filter(|_| all & (ALT | CONTROL | META) == 0);
    events.push(event(if text.is_some() { "keyDown" } else { "rawKeyDown" }, &chord.key, all, text));
    events.push(event("keyUp", &chord.key, all, None));
    for held in chord.modifiers.iter().rev() {
        mask &= !held.modifier;
        events.push(event("keyUp", held, mask, None));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(spec: &str) -> Vec<(String, String, u64, Option<String>)> {
        parse(spec)
            .unwrap()
            .iter()
            .flat_map(events)
            .map(|event| {
                (
                    event["type"].as_str().unwrap().to_owned(),
                    event["key"].as_str().unwrap().to_owned(),
                    event["modifiers"].as_u64().unwrap(),
                    event["text"].as_str().map(str::to_owned),
                )
            })
            .collect()
    }

    fn row(kind: &str, key: &str, modifiers: u64, text: Option<&str>) -> (String, String, u64, Option<String>) {
        (kind.into(), key.into(), modifiers, text.map(str::to_owned))
    }

    #[test]
    fn enter_types_a_return_and_shortcuts_type_nothing() {
        assert_eq!(kinds("enter"), [row("keyDown", "Enter", 0, Some("\r")), row("keyUp", "Enter", 0, None)]);
        assert_eq!(
            kinds("Control+a"),
            [
                row("rawKeyDown", "Control", 2, None),
                row("rawKeyDown", "a", 2, None),
                row("keyUp", "a", 2, None),
                row("keyUp", "Control", 0, None),
            ]
        );
        assert_eq!(kinds("Shift+x")[1], row("keyDown", "X", 8, Some("X")));
        assert_eq!(kinds("Tab Tab").len(), 4);
        assert_eq!(kinds("Control++")[1].1, "+");
        let f5 = &events(&parse("F5").unwrap()[0])[0];
        assert_eq!((f5["code"].as_str(), f5["windowsVirtualKeyCode"].as_u64()), (Some("F5"), Some(116)));
    }

    #[test]
    fn unknown_keys_and_modifiers_say_what_works() {
        assert!(parse("Hyper+a").unwrap_err().contains("Unknown modifier"));
        assert!(parse("Enterr").unwrap_err().contains("Unknown key"));
        assert!(parse("  ").is_err());
    }
}
