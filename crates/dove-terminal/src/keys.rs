//! Translate GPUI keystrokes into the byte sequences a terminal expects (xterm style).

use alacritty_terminal::term::TermMode;
use gpui::Keystroke;

/// xterm's modifier parameter: 1 + shift(1) + alt(2) + ctrl(4).
fn modifier_param(keystroke: &Keystroke) -> u8 {
    let mods = keystroke.modifiers;
    1 + mods.shift as u8 + ((mods.alt as u8) << 1) + ((mods.control as u8) << 2)
}

/// Bytes to send for `keystroke`, or `None` when the terminal should not consume it.
pub(crate) fn to_esc_bytes(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let mods = keystroke.modifiers;
    if mods.platform {
        return None;
    }
    let param = modifier_param(keystroke);
    let app_cursor = mode.contains(TermMode::APP_CURSOR);

    // Cursor and editing keys: CSI 1;m X with modifiers, SS3/CSI X without.
    let cursor_key = |letter: char| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[1;{param}{letter}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let tilde_key = |code: u8| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[{code};{param}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    let function_key = |n: u8| -> Vec<u8> {
        match n {
            1..=4 => {
                let letter = (b'P' + n - 1) as char;
                if param > 1 {
                    format!("\x1b[1;{param}{letter}").into_bytes()
                } else {
                    format!("\x1bO{letter}").into_bytes()
                }
            }
            5 => tilde_key(15),
            6..=10 => tilde_key(n + 11),
            11 | 12 => tilde_key(n + 12),
            _ => Vec::new(),
        }
    };

    let bytes = match keystroke.key.as_str() {
        "enter" => {
            if mods.alt {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            }
        }
        "backspace" => match (mods.control, mods.alt) {
            (true, _) => b"\x08".to_vec(),
            (false, true) => b"\x1b\x7f".to_vec(),
            (false, false) => b"\x7f".to_vec(),
        },
        "tab" => {
            if mods.shift {
                b"\x1b[Z".to_vec()
            } else {
                b"\t".to_vec()
            }
        }
        "escape" => b"\x1b".to_vec(),
        "up" => cursor_key('A'),
        "down" => cursor_key('B'),
        "right" => cursor_key('C'),
        "left" => cursor_key('D'),
        "home" => cursor_key('H'),
        "end" => cursor_key('F'),
        "insert" => tilde_key(2),
        "delete" => tilde_key(3),
        "pageup" => tilde_key(5),
        "pagedown" => tilde_key(6),
        key if key.len() > 1 && key.starts_with('f') && key[1..].parse::<u8>().is_ok() => {
            let bytes = function_key(key[1..].parse().unwrap_or(0));
            if bytes.is_empty() {
                return None;
            }
            bytes
        }
        "space" => {
            if mods.control {
                vec![0]
            } else if mods.alt {
                b"\x1b ".to_vec()
            } else {
                b" ".to_vec()
            }
        }
        key => {
            if mods.control {
                let control = control_byte(key)?;
                if mods.alt {
                    vec![0x1b, control]
                } else {
                    vec![control]
                }
            } else {
                let text = keystroke.key_char.as_deref().or_else(|| {
                    // Plain single characters arrive without key_char on some layouts.
                    (key.chars().count() == 1).then_some(key)
                })?;
                let mut bytes = Vec::with_capacity(text.len() + 1);
                if mods.alt {
                    bytes.push(0x1b);
                }
                bytes.extend_from_slice(text.as_bytes());
                bytes
            }
        }
    };
    Some(bytes)
}

/// The C0 control byte for Ctrl+`key`.
fn control_byte(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let byte = match ch.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' => 0x1f,
        '8' | '?' => 0x7f,
        '/' => 0x1f,
        _ => return None,
    };
    Some(byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keystroke(source: &'static str) -> Keystroke {
        Keystroke::parse(source).unwrap()
    }

    #[test]
    fn control_letters_map_to_c0() {
        let bytes = to_esc_bytes(&keystroke("ctrl-c"), TermMode::empty()).unwrap();
        assert_eq!(bytes, vec![3]);
        let bytes = to_esc_bytes(&keystroke("ctrl-l"), TermMode::empty()).unwrap();
        assert_eq!(bytes, vec![12]);
    }

    #[test]
    fn arrows_follow_cursor_mode() {
        assert_eq!(
            to_esc_bytes(&keystroke("up"), TermMode::empty()).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            to_esc_bytes(&keystroke("up"), TermMode::APP_CURSOR).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            to_esc_bytes(&keystroke("ctrl-right"), TermMode::empty()).unwrap(),
            b"\x1b[1;5C"
        );
    }

    #[test]
    fn function_keys() {
        assert_eq!(to_esc_bytes(&keystroke("f1"), TermMode::empty()).unwrap(), b"\x1bOP");
        assert_eq!(to_esc_bytes(&keystroke("f5"), TermMode::empty()).unwrap(), b"\x1b[15~");
        assert_eq!(to_esc_bytes(&keystroke("f12"), TermMode::empty()).unwrap(), b"\x1b[24~");
    }
}
