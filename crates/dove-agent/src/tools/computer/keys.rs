//! `keys` of the `key` op: space-separated chords such as `ctrl+s`,
//! `alt+f4`, `shift+tab*3`, `enter`, parsed to virtual-key codes
//! ([`dove_os::desktop::Key`]).

pub use dove_os::desktop::Key;
use dove_os::desktop::{COMMAND_KEY, VK_CONTROL, VK_META, VK_MENU, VK_RETURN, VK_SHIFT, VK_TAB};

/// Modifiers held, then the key pressed `repeat` times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: Vec<u16>,
    pub key: Key,
    pub repeat: u32,
}

const MAX_REPEAT: u32 = 50;
const MAX_CHORDS: usize = 40;

/// The names of the key next to Alt: ⌘ on macOS, the Windows or Super key
/// elsewhere.
const META: [&str; 5] = ["win", "windows", "meta", "super", "cmd"];

fn modifier(name: &str) -> Option<u16> {
    match name {
        "ctrl" | "control" => Some(VK_CONTROL),
        "shift" => Some(VK_SHIFT),
        "alt" | "option" => Some(VK_MENU),
        _ if COMMAND_KEY && META.contains(&name) => Some(VK_META),
        _ => None,
    }
}

fn named(name: &str) -> Option<u16> {
    Some(match name {
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => 0x1B,
        "space" => 0x20,
        "backspace" | "back" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "menu" | "apps" | "contextmenu" => 0x5D,
        "capslock" => 0x14,
        "numlock" => 0x90,
        "scrolllock" => 0x91,
        "pause" => 0x13,
        "printscreen" | "prtsc" => 0x2C,
        "plus" => 0xBB,
        "minus" => 0xBD,
        _ => {
            if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok())
                && (1..=24).contains(&n)
            {
                return Some(0x70 + n - 1);
            }
            return None;
        },
    })
}

fn key(name: &str) -> Result<Key, String> {
    if let Some(vk) = named(name) {
        return Ok(Key::Vk(vk));
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Ok(Key::Vk(c.to_ascii_uppercase() as u16)),
        (Some(c), None) => Ok(Key::Char(c)),
        _ => Err(format!(
            "Unknown key `{name}`: use a letter, digit or character, enter, tab, esc, space, backspace, delete, \
             insert, home, end, pageup, pagedown, up, down, left, right, f1-f24, menu."
        )),
    }
}

/// Parse `spec` (`ctrl+shift+s`, `alt+f enter`, `down*3`).
pub fn parse(spec: &str) -> Result<Vec<Chord>, String> {
    let mut chords = Vec::new();
    for word in spec.split_whitespace() {
        let (word, repeat) = match word.rsplit_once('*') {
            Some((head, count)) if !head.is_empty() && count.chars().all(|c| c.is_ascii_digit()) && !count.is_empty() => {
                let repeat: u32 = count.parse().map_err(|_| format!("Bad repeat in `{word}`."))?;
                if repeat == 0 || repeat > MAX_REPEAT {
                    return Err(format!("Repeat a key 1 to {MAX_REPEAT} times (`{word}`)."));
                }
                (head, repeat)
            },
            _ => (word, 1),
        };
        let lower = word.to_lowercase();
        // `ctrl++` is ctrl and the plus key; a lone `+` is the plus key.
        let (mods, last) = match lower.strip_suffix("++") {
            Some(head) => (head, "+"),
            None if lower == "+" => ("", "+"),
            None => match lower.rsplit_once('+') {
                Some((head, last)) => (head, last),
                None => ("", lower.as_str()),
            },
        };
        let meta = |name: &str| META.contains(&name);
        if !COMMAND_KEY && (meta(last) || mods.split('+').any(meta)) {
            let key = if cfg!(windows) { "The Windows key" } else { "The Super key" };
            return Err(format!("{key} acts on the whole system, not one window; it isn't allowed."));
        }
        let mut held = Vec::new();
        for name in mods.split('+').filter(|name| !name.is_empty()) {
            let known = if COMMAND_KEY { "cmd, ctrl, shift, alt" } else { "ctrl, shift, alt" };
            let vk = modifier(name).ok_or_else(|| format!("Unknown modifier `{name}` in `{word}`: use {known}."))?;
            if !held.contains(&vk) {
                held.push(vk);
            }
        }
        let key = match modifier(last) {
            // A lone modifier (`alt` to open a menu bar).
            Some(vk) if held.is_empty() => Key::Vk(vk),
            Some(_) => return Err(format!("`{word}` ends in a modifier; name the key it modifies.")),
            None => key(last)?,
        };
        chords.push(Chord { mods: held, key, repeat });
        if chords.len() > MAX_CHORDS {
            return Err(format!("At most {MAX_CHORDS} chords per call."));
        }
    }
    if chords.is_empty() {
        return Err("`keys` is empty: give chords such as `ctrl+s` or `enter`.".into());
    }
    Ok(chords)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(mods: &[u16], key: Key, repeat: u32) -> Chord {
        Chord { mods: mods.to_vec(), key, repeat }
    }

    #[test]
    fn chords_parse_to_virtual_keys() {
        assert_eq!(parse("ctrl+s").unwrap(), [chord(&[VK_CONTROL], Key::Vk(b'S' as u16), 1)]);
        assert_eq!(
            parse(" Ctrl+Shift+T  enter ").unwrap(),
            [chord(&[VK_CONTROL, VK_SHIFT], Key::Vk(b'T' as u16), 1), chord(&[], Key::Vk(VK_RETURN), 1)]
        );
        assert_eq!(parse("alt+f4").unwrap(), [chord(&[VK_MENU], Key::Vk(0x73), 1)]);
        assert_eq!(parse("shift+tab*3").unwrap(), [chord(&[VK_SHIFT], Key::Vk(VK_TAB), 3)]);
        assert_eq!(parse("ctrl++").unwrap(), [chord(&[VK_CONTROL], Key::Char('+'), 1)]);
        assert_eq!(parse("+").unwrap(), [chord(&[], Key::Char('+'), 1)]);
        assert_eq!(parse("ctrl+/").unwrap(), [chord(&[VK_CONTROL], Key::Char('/'), 1)]);
        assert_eq!(parse("alt").unwrap(), [chord(&[], Key::Vk(VK_MENU), 1)]);
        assert_eq!(parse("5").unwrap(), [chord(&[], Key::Vk(b'5' as u16), 1)]);
    }

    #[test]
    fn bad_and_system_wide_chords_are_refused() {
        if COMMAND_KEY {
            // ⌘ is what a Mac app's shortcuts use.
            assert_eq!(parse("cmd+s").unwrap(), [chord(&[VK_META], Key::Vk(b'S' as u16), 1)]);
            assert_eq!(parse("ctrl+cmd+f").unwrap(), [chord(&[VK_CONTROL, VK_META], Key::Vk(b'F' as u16), 1)]);
        } else {
            assert!(parse("win+l").unwrap_err().contains("key acts on the whole system"));
            assert!(parse("ctrl+win+d").unwrap_err().contains("key acts on the whole system"));
            assert!(parse("super").unwrap_err().contains("key acts on the whole system"));
        }
        assert!(parse("hyper+a").unwrap_err().contains("Unknown modifier"));
        assert!(parse("ctrl+shift").unwrap_err().contains("ends in a modifier"));
        assert!(parse("banana").unwrap_err().contains("Unknown key"));
        assert!(parse("tab*0").is_err());
        assert!(parse("tab*99").is_err());
        assert!(parse("   ").is_err());
    }
}
