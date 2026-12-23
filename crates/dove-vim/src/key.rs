//! UI-agnostic Vim key representation and key sequence parsing.

use std::fmt;

use dove_types::{Keystroke, Modifiers};
use serde::{Deserialize, Serialize};

/// Key code recognized by [`crate::VimEngine`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VimKeyCode {
    Char(char),
    Escape,
    Enter,
    Tab,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
}

/// A single key press fed into [`crate::VimEngine`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct VimKey {
    pub code: VimKeyCode,
    pub modifiers: Modifiers,
}

impl VimKey {
    /// Construct a key press with the given code and modifiers.
    pub const fn new(code: VimKeyCode, modifiers: Modifiers) -> Self {
        Self { code, modifiers }
    }

    /// Plain character key press (automatically sets `shift` for uppercase ASCII letters).
    pub const fn char(ch: char) -> Self {
        let mut modifiers = Modifiers::NONE;
        if ch.is_ascii_uppercase() {
            modifiers.shift = true;
        }
        Self { code: VimKeyCode::Char(ch), modifiers }
    }

    /// Control + character key press (e.g. `<C-r>`, `<C-v>`).
    pub const fn ctrl(ch: char) -> Self {
        let mut modifiers = Modifiers::NONE;
        modifiers.control = true;
        Self { code: VimKeyCode::Char(ch), modifiers }
    }

    /// Plain Escape key press.
    pub const fn escape() -> Self {
        Self::new(VimKeyCode::Escape, Modifiers::NONE)
    }

    /// Plain Enter / Return key press.
    pub const fn enter() -> Self {
        Self::new(VimKeyCode::Enter, Modifiers::NONE)
    }

    /// Plain Tab key press.
    pub const fn tab() -> Self {
        Self::new(VimKeyCode::Tab, Modifiers::NONE)
    }

    /// Plain Backspace key press.
    pub const fn backspace() -> Self {
        Self::new(VimKeyCode::Backspace, Modifiers::NONE)
    }

    /// True if neither Control, Alt, Platform, nor Function is held.
    pub const fn is_unmodified_or_shift(self) -> bool {
        !self.modifiers.control && !self.modifiers.alt && !self.modifiers.platform && !self.modifiers.function
    }

    /// True if only Control is held (no Alt, Platform, Function).
    pub const fn is_ctrl_only(self) -> bool {
        self.modifiers.control && !self.modifiers.alt && !self.modifiers.platform && !self.modifiers.function
    }

    /// True if this key acts as Vim's Escape (`<Esc>` or `<C-[>`).
    pub const fn is_escape(self) -> bool {
        matches!(self.code, VimKeyCode::Escape) && !self.modifiers.control && !self.modifiers.alt && !self.modifiers.platform
            || matches!(self.code, VimKeyCode::Char('[')) && self.is_ctrl_only() && !self.modifiers.shift
    }

    /// Convert a UI-agnostic [`Keystroke`] into a [`VimKey`], if representable.
    pub fn from_keystroke(ks: &Keystroke) -> Option<Self> {
        let mut modifiers = ks.modifiers;
        let lower = ks.key.to_ascii_lowercase();
        let code = match lower.as_str() {
            "escape" | "esc" => VimKeyCode::Escape,
            "enter" | "return" | "cr" => VimKeyCode::Enter,
            "tab" => VimKeyCode::Tab,
            "backspace" | "bs" => VimKeyCode::Backspace,
            "delete" | "del" => VimKeyCode::Delete,
            "left" => VimKeyCode::Left,
            "right" => VimKeyCode::Right,
            "up" => VimKeyCode::Up,
            "down" => VimKeyCode::Down,
            "home" => VimKeyCode::Home,
            "end" => VimKeyCode::End,
            "pageup" | "page_up" => VimKeyCode::PageUp,
            "pagedown" | "page_down" => VimKeyCode::PageDown,
            "space" => VimKeyCode::Char(' '),
            key if key.starts_with('f') && key.len() >= 2 => {
                if let Ok(n) = key[1..].parse::<u8>()
                    && (1..=24).contains(&n)
                {
                    VimKeyCode::F(n)
                } else {
                    return None;
                }
            }
            _ => {
                // When unmodified (or shift-only), prefer `key_char` so shifted punctuation
                // like `$`, `^`, `~`, `"`, `{`, `}`, `:` preserves the exact character produced
                // by the user's keyboard layout.
                let ch = if !modifiers.control && !modifiers.alt && !modifiers.platform {
                    let ch = ks
                        .key_char
                        .as_deref()
                        .and_then(|s| {
                            let mut chars = s.chars();
                            let first = chars.next()?;
                            chars.next().is_none().then_some(first)
                        })
                        .or_else(|| {
                            let mut chars = ks.key.chars();
                            let first = chars.next()?;
                            if chars.next().is_some() {
                                return None;
                            }
                            if modifiers.shift && first.is_ascii_alphabetic() { Some(first.to_ascii_uppercase()) } else { Some(first) }
                        })?;
                    // Normalize `shift` so shifted punctuation (`>`, `<`, `?`, `:`, etc.)
                    // matches `VimKey::char(ch)` in user mappings (which only sets `shift`
                    // for uppercase ASCII letters).
                    modifiers.shift = ch.is_ascii_uppercase();
                    ch
                } else {
                    let mut chars = ks.key.chars();
                    let first = chars.next()?;
                    if chars.next().is_some() {
                        return None;
                    }
                    first.to_ascii_lowercase()
                };
                VimKeyCode::Char(ch)
            }
        };
        Some(Self { code, modifiers })
    }

    /// Convert back to a [`Keystroke`].
    pub fn to_keystroke(self) -> Keystroke {
        let mut modifiers = self.modifiers;
        match self.code {
            VimKeyCode::Char(' ') => {
                let key_char = (!modifiers.control && !modifiers.alt && !modifiers.platform).then(|| " ".to_string());
                Keystroke { modifiers, key: "space".to_string(), key_char }
            }
            VimKeyCode::Char(ch) => {
                if ch.is_ascii_uppercase() {
                    modifiers.shift = true;
                }
                let key = if ch.is_ascii_alphabetic() { ch.to_ascii_lowercase().to_string() } else { ch.to_string() };
                let key_char = (!modifiers.control && !modifiers.alt && !modifiers.platform).then(|| ch.to_string());
                Keystroke { modifiers, key, key_char }
            }
            VimKeyCode::Escape => Keystroke { modifiers, key: "escape".to_string(), key_char: None },
            VimKeyCode::Enter => Keystroke { modifiers, key: "enter".to_string(), key_char: None },
            VimKeyCode::Tab => Keystroke { modifiers, key: "tab".to_string(), key_char: None },
            VimKeyCode::Backspace => Keystroke { modifiers, key: "backspace".to_string(), key_char: None },
            VimKeyCode::Delete => Keystroke { modifiers, key: "delete".to_string(), key_char: None },
            VimKeyCode::Left => Keystroke { modifiers, key: "left".to_string(), key_char: None },
            VimKeyCode::Right => Keystroke { modifiers, key: "right".to_string(), key_char: None },
            VimKeyCode::Up => Keystroke { modifiers, key: "up".to_string(), key_char: None },
            VimKeyCode::Down => Keystroke { modifiers, key: "down".to_string(), key_char: None },
            VimKeyCode::Home => Keystroke { modifiers, key: "home".to_string(), key_char: None },
            VimKeyCode::End => Keystroke { modifiers, key: "end".to_string(), key_char: None },
            VimKeyCode::PageUp => Keystroke { modifiers, key: "pageup".to_string(), key_char: None },
            VimKeyCode::PageDown => Keystroke { modifiers, key: "pagedown".to_string(), key_char: None },
            VimKeyCode::F(n) => Keystroke { modifiers, key: format!("f{n}"), key_char: None },
        }
    }

    /// Parse a Vim key notation string into a sequence of [`VimKey`]s.
    ///
    /// Supports angle-bracket keys such as `<Esc>`, `<CR>`, `<Tab>`, `<BS>`, `<Del>`,
    /// `<Space>`, `<Up>`, `<Down>`, `<Left>`, `<Right>`, `<C-v>`, `<C-r>`, `<C-d>`,
    /// `<C-u>`, `<M-x>`, `<S-Tab>`, `<F1>`..`<F24>`, as well as literal characters.
    pub fn parse_sequence(input: &str) -> Vec<Self> {
        let mut out = Vec::new();
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'<'
                && let Some(close_rel) = input[i + 1..].find('>')
            {
                let token = &input[i + 1..i + 1 + close_rel];
                if let Some(parsed) = parse_angle_token(token) {
                    out.push(parsed);
                    i += close_rel + 2;
                    continue;
                }
            }
            let ch = input[i..].chars().next().expect("valid UTF-8 char");
            out.push(Self::char(ch));
            i += ch.len_utf8();
        }
        out
    }
}

pub(crate) fn parse_angle_token(token: &str) -> Option<VimKey> {
    if token.is_empty() {
        return None;
    }
    let mut modifiers = Modifiers::NONE;
    let mut rest = token;
    while let Some((prefix, tail)) = rest.split_once('-') {
        if tail.is_empty() {
            break;
        }
        match prefix.to_ascii_lowercase().as_str() {
            "c" | "ctrl" | "control" => modifiers.control = true,
            "s" | "shift" => modifiers.shift = true,
            "a" | "m" | "alt" | "meta" | "opt" => modifiers.alt = true,
            "d" | "cmd" | "super" | "win" => modifiers.platform = true,
            _ => return None,
        }
        rest = tail;
    }

    let code = match rest.to_ascii_lowercase().as_str() {
        "esc" | "escape" => VimKeyCode::Escape,
        "cr" | "enter" | "return" => VimKeyCode::Enter,
        "tab" => VimKeyCode::Tab,
        "bs" | "backspace" => VimKeyCode::Backspace,
        "del" | "delete" => VimKeyCode::Delete,
        "space" => VimKeyCode::Char(' '),
        "lt" => VimKeyCode::Char('<'),
        "gt" => VimKeyCode::Char('>'),
        "bar" => VimKeyCode::Char('|'),
        "bslash" => VimKeyCode::Char('\\'),
        "left" => VimKeyCode::Left,
        "right" => VimKeyCode::Right,
        "up" => VimKeyCode::Up,
        "down" => VimKeyCode::Down,
        "home" => VimKeyCode::Home,
        "end" => VimKeyCode::End,
        "pageup" | "pgup" => VimKeyCode::PageUp,
        "pagedown" | "pgdn" => VimKeyCode::PageDown,
        key if key.starts_with('f') && key.len() >= 2 => {
            let n = key[1..].parse::<u8>().ok()?;
            if (1..=24).contains(&n) {
                VimKeyCode::F(n)
            } else {
                return None;
            }
        }
        _ => {
            let mut chars = rest.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            if modifiers.control || modifiers.alt || modifiers.platform {
                VimKeyCode::Char(ch.to_ascii_lowercase())
            } else if modifiers.shift && ch.is_ascii_alphabetic() {
                VimKeyCode::Char(ch.to_ascii_uppercase())
            } else {
                if ch.is_ascii_uppercase() {
                    modifiers.shift = true;
                }
                VimKeyCode::Char(ch)
            }
        }
    };
    Some(VimKey { code, modifiers })
}

impl From<VimKey> for Keystroke {
    fn from(value: VimKey) -> Self {
        value.to_keystroke()
    }
}

impl TryFrom<&Keystroke> for VimKey {
    type Error = ();

    fn try_from(value: &Keystroke) -> Result<Self, Self::Error> {
        Self::from_keystroke(value).ok_or(())
    }
}

impl fmt::Display for VimKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_special_mod = self.modifiers.control || self.modifiers.alt || self.modifiers.platform;
        match self.code {
            VimKeyCode::Char(ch) if !has_special_mod && ch != ' ' => write!(f, "{ch}"),
            _ => {
                f.write_str("<")?;
                if self.modifiers.control {
                    f.write_str("C-")?;
                }
                if self.modifiers.alt {
                    f.write_str("A-")?;
                }
                if self.modifiers.platform {
                    f.write_str("D-")?;
                }
                if self.modifiers.shift && !matches!(self.code, VimKeyCode::Char(_)) {
                    f.write_str("S-")?;
                }
                match self.code {
                    VimKeyCode::Char(' ') => f.write_str("Space")?,
                    VimKeyCode::Char(ch) => write!(f, "{ch}")?,
                    VimKeyCode::Escape => f.write_str("Esc")?,
                    VimKeyCode::Enter => f.write_str("CR")?,
                    VimKeyCode::Tab => f.write_str("Tab")?,
                    VimKeyCode::Backspace => f.write_str("BS")?,
                    VimKeyCode::Delete => f.write_str("Del")?,
                    VimKeyCode::Left => f.write_str("Left")?,
                    VimKeyCode::Right => f.write_str("Right")?,
                    VimKeyCode::Up => f.write_str("Up")?,
                    VimKeyCode::Down => f.write_str("Down")?,
                    VimKeyCode::Home => f.write_str("Home")?,
                    VimKeyCode::End => f.write_str("End")?,
                    VimKeyCode::PageUp => f.write_str("PageUp")?,
                    VimKeyCode::PageDown => f.write_str("PageDown")?,
                    VimKeyCode::F(n) => write!(f, "F{n}")?,
                }
                f.write_str(">")
            }
        }
    }
}
