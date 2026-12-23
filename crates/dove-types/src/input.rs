//! Keyboard input, command IDs, and keybinding context predicate evaluation.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Modifier key state accompanying a [`Keystroke`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    #[serde(default)]
    pub control: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub platform: bool,
    #[serde(default)]
    pub function: bool,
}

impl Modifiers {
    pub const NONE: Self = Self { control: false, alt: false, shift: false, platform: false, function: false };

    pub fn modified(self) -> bool {
        self.control || self.alt || self.shift || self.platform || self.function
    }
}

/// A UI-agnostic keystroke.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Keystroke {
    pub modifiers: Modifiers,
    pub key: String,
    pub key_char: Option<String>,
}

/// Error returned when parsing a keystroke string such as `"cmd-shift-p"`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeystrokeParseError(pub String);

impl fmt::Display for KeystrokeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid keystroke: {:?}", self.0)
    }
}

impl std::error::Error for KeystrokeParseError {}

impl Keystroke {
    /// Parse a dash-separated keystroke like `"ctrl-shift-k"`, `"cmd-p"`, or `"-"`.
    pub fn parse(input: &str) -> Result<Self, KeystrokeParseError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(KeystrokeParseError(input.to_string()));
        }
        if trimmed == "-" {
            return Ok(Self { modifiers: Modifiers::NONE, key: "-".to_string(), key_char: Some("-".to_string()) });
        }

        let mut modifiers = Modifiers::NONE;
        let mut key: Option<String> = None;

        // Handle trailing "-" as the key itself (e.g. "cmd--").
        let (prefix, trailing_dash) = if let Some(rest) = trimmed.strip_suffix("--") { (rest, true) } else { (trimmed, false) };

        let parts: Vec<&str> = prefix.split('-').collect();
        let last_idx = parts.len() - 1;
        for (idx, part) in parts.iter().enumerate() {
            let lower = part.to_ascii_lowercase();
            let is_last = idx == last_idx && !trailing_dash;
            if !is_last {
                match lower.as_str() {
                    "ctrl" | "control" => modifiers.control = true,
                    "alt" | "opt" | "option" => modifiers.alt = true,
                    "shift" => modifiers.shift = true,
                    "cmd" | "super" | "win" | "platform" | "meta" => modifiers.platform = true,
                    "secondary" => {
                        if cfg!(target_os = "macos") {
                            modifiers.platform = true;
                        } else {
                            modifiers.control = true;
                        }
                    }
                    "fn" | "function" => modifiers.function = true,
                    _ => return Err(KeystrokeParseError(input.to_string())),
                }
            } else {
                if part.is_empty() {
                    return Err(KeystrokeParseError(input.to_string()));
                }
                if part.len() == 1 && part.as_bytes()[0].is_ascii_uppercase() {
                    modifiers.shift = true;
                }
                key = Some(lower);
            }
        }
        if trailing_dash {
            key = Some("-".to_string());
        }

        let key = key.ok_or_else(|| KeystrokeParseError(input.to_string()))?;
        let key_char = (!modifiers.control && !modifiers.platform && !modifiers.alt && key.chars().count() == 1).then(|| {
            if modifiers.shift && key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic() {
                key.to_ascii_uppercase()
            } else {
                key.clone()
            }
        });
        Ok(Self { modifiers, key, key_char })
    }
}

impl fmt::Display for Keystroke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.control {
            f.write_str("ctrl-")?;
        }
        if self.modifiers.alt {
            f.write_str("alt-")?;
        }
        if self.modifiers.shift {
            f.write_str("shift-")?;
        }
        if self.modifiers.platform {
            f.write_str("cmd-")?;
        }
        if self.modifiers.function {
            f.write_str("fn-")?;
        }
        f.write_str(&self.key)
    }
}

/// Stable identifier for an invokable command (e.g. `"dove::OpenSettings"`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct CommandId(pub String);

impl CommandId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for CommandId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl From<String> for CommandId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A single level in the UI focus context stack (outermost to innermost).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct KeyContext {
    entries: BTreeMap<String, Option<String>>,
}

impl KeyContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a bare presence flag such as `"Editor"` or `"vim_mode"`.
    pub fn add(&mut self, key: impl Into<String>) {
        self.entries.insert(key.into(), None);
    }

    /// Set a key/value pair such as `("vim_mode", "normal")`.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.entries.insert(key.into(), Some(value.into()));
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).and_then(|v| v.as_deref())
    }
}

/// Boolean predicate evaluated against a stack of [`KeyContext`] frames.
///
/// Grammar (lowest to highest precedence):
/// - `a || b` (logical OR)
/// - `a && b` (logical AND)
/// - `a > b` (descendant: an ancestor matches `a` and a deeper frame matches `b`)
/// - `!a` (logical NOT)
/// - `key == value`, `key != value`, `ident`, `(expr)`
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum KeyBindingContextPredicate {
    Identifier(String),
    Equal(String, String),
    NotEqual(String, String),
    Not(Box<Self>),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Descendant(Box<Self>, Box<Self>),
}

/// Error returned when parsing a [`KeyBindingContextPredicate`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PredicateParseError {
    pub message: String,
    pub position: usize,
}

impl fmt::Display for PredicateParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "context predicate parse error at byte {}: {}", self.position, self.message)
    }
}

impl std::error::Error for PredicateParseError {}

impl KeyBindingContextPredicate {
    pub fn parse(input: &str) -> Result<Self, PredicateParseError> {
        let mut parser = PredicateParser::new(input);
        let pred = parser.parse_or()?;
        parser.skip_ws();
        if !parser.is_eof() {
            return Err(parser.err("unexpected trailing token"));
        }
        Ok(pred)
    }

    /// Evaluate this predicate against an outermost-to-innermost context stack.
    pub fn eval(&self, stack: &[KeyContext]) -> bool {
        match self {
            Self::Identifier(name) => stack.iter().any(|ctx| ctx.contains(name)),
            Self::Equal(key, expected) => stack.iter().rev().find_map(|ctx| ctx.get(key)).is_some_and(|v| v == expected),
            Self::NotEqual(key, expected) => stack.iter().rev().find_map(|ctx| ctx.get(key)).is_none_or(|v| v != expected),
            Self::Not(inner) => !inner.eval(stack),
            Self::And(lhs, rhs) => lhs.eval(stack) && rhs.eval(stack),
            Self::Or(lhs, rhs) => lhs.eval(stack) || rhs.eval(stack),
            Self::Descendant(parent, child) => {
                for split in 1..stack.len() {
                    if parent.eval(&stack[..split]) && child.eval(&stack[split..]) {
                        return true;
                    }
                }
                false
            }
        }
    }
}

const MAX_PREDICATE_DEPTH: usize = 64;

struct PredicateParser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> PredicateParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0, depth: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn skip_ws(&mut self) {
        let rest = self.rest();
        let trimmed = rest.trim_start();
        self.pos += rest.len() - trimmed.len();
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip_ws();
        if self.rest().starts_with(token) {
            self.pos += token.len();
            true
        } else {
            false
        }
    }

    fn err(&self, message: impl Into<String>) -> PredicateParseError {
        PredicateParseError { message: message.into(), position: self.pos }
    }

    fn parse_or(&mut self) -> Result<KeyBindingContextPredicate, PredicateParseError> {
        let mut lhs = self.parse_and()?;
        while self.eat("||") {
            let rhs = self.parse_and()?;
            lhs = KeyBindingContextPredicate::Or(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<KeyBindingContextPredicate, PredicateParseError> {
        let mut lhs = self.parse_descendant()?;
        while self.eat("&&") {
            let rhs = self.parse_descendant()?;
            lhs = KeyBindingContextPredicate::And(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_descendant(&mut self) -> Result<KeyBindingContextPredicate, PredicateParseError> {
        let mut lhs = self.parse_unary()?;
        while self.eat(">") {
            let rhs = self.parse_unary()?;
            lhs = KeyBindingContextPredicate::Descendant(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<KeyBindingContextPredicate, PredicateParseError> {
        self.skip_ws();
        if self.rest().starts_with('!') && !self.rest().starts_with("!=") {
            if self.depth >= MAX_PREDICATE_DEPTH {
                return Err(self.err("predicate nesting too deep"));
            }
            self.pos += 1;
            self.depth += 1;
            let inner = self.parse_unary();
            self.depth -= 1;
            return Ok(KeyBindingContextPredicate::Not(Box::new(inner?)));
        }
        self.parse_atom()
    }

    fn parse_atom(&mut self) -> Result<KeyBindingContextPredicate, PredicateParseError> {
        self.skip_ws();
        if self.eat("(") {
            if self.depth >= MAX_PREDICATE_DEPTH {
                return Err(self.err("predicate nesting too deep"));
            }
            self.depth += 1;
            let inner = self.parse_or();
            self.depth -= 1;
            let inner = inner?;
            if !self.eat(")") {
                return Err(self.err("expected closing ')'"));
            }
            return Ok(inner);
        }

        let ident = self.parse_ident()?;
        if self.eat("==") {
            let val = self.parse_value()?;
            Ok(KeyBindingContextPredicate::Equal(ident, val))
        } else if self.eat("!=") {
            let val = self.parse_value()?;
            Ok(KeyBindingContextPredicate::NotEqual(ident, val))
        } else {
            Ok(KeyBindingContextPredicate::Identifier(ident))
        }
    }

    fn parse_ident(&mut self) -> Result<String, PredicateParseError> {
        self.skip_ws();
        let start = self.pos;
        for (offset, ch) in self.rest().char_indices() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':') {
                self.pos = start + offset + ch.len_utf8();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(self.err("expected identifier"));
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_value(&mut self) -> Result<String, PredicateParseError> {
        self.skip_ws();
        if self.rest().starts_with('"') || self.rest().starts_with('\'') {
            let quote = self.rest().chars().next().unwrap();
            self.pos += quote.len_utf8();
            let start = self.pos;
            while let Some(ch) = self.rest().chars().next() {
                if ch == quote {
                    let out = self.src[start..self.pos].to_string();
                    self.pos += ch.len_utf8();
                    return Ok(out);
                }
                self.pos += ch.len_utf8();
            }
            return Err(self.err("unterminated string literal"));
        }
        self.parse_ident()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keystroke_parse_and_display() {
        let k = Keystroke::parse("cmd-shift-p").unwrap();
        assert!(k.modifiers.platform && k.modifiers.shift && !k.modifiers.control);
        assert_eq!(k.key, "p");
        assert_eq!(k.to_string(), "shift-cmd-p");

        let dash = Keystroke::parse("cmd--").unwrap();
        assert_eq!(dash.key, "-");
        assert!(dash.modifiers.platform);

        assert!(Keystroke::parse("").is_err());
        assert!(Keystroke::parse("unknownmod-a").is_err());

        // Single uppercase letters and `shift-<letter>` normalize identically.
        let upper = Keystroke::parse("A").unwrap();
        let shift_a = Keystroke::parse("shift-a").unwrap();
        assert_eq!(upper, shift_a);
        assert!(upper.modifiers.shift);
        assert_eq!(upper.key, "a");
        assert_eq!(upper.key_char.as_deref(), Some("A"));

        // `secondary` maps to platform (Cmd) on macOS and control elsewhere.
        let sec = Keystroke::parse("secondary-shift-p").unwrap();
        assert_eq!(sec.key, "p");
        assert!(sec.modifiers.shift);
        assert_eq!(sec.modifiers.platform, cfg!(target_os = "macos"));
        assert_eq!(sec.modifiers.control, !cfg!(target_os = "macos"));
    }

    #[test]
    fn predicate_rejects_excessive_nesting() {
        let deep = format!("{}Editor{}", "(".repeat(100), ")".repeat(100));
        assert!(KeyBindingContextPredicate::parse(&deep).is_err());
        let bangs = format!("{}Editor", "!".repeat(100));
        assert!(KeyBindingContextPredicate::parse(&bangs).is_err());
    }

    #[test]
    fn predicate_evaluates_boolean_and_descendant_rules() {
        let mut ws = KeyContext::new();
        ws.add("Workspace");
        let mut editor = KeyContext::new();
        editor.add("Editor");
        editor.set("vim_mode", "normal");
        let stack = [ws, editor];

        let p1 = KeyBindingContextPredicate::parse("Workspace > (Editor && vim_mode == normal && !menu)").unwrap();
        assert!(p1.eval(&stack));

        let p2 = KeyBindingContextPredicate::parse("Editor > Workspace").unwrap();
        assert!(!p2.eval(&stack));

        let p3 = KeyBindingContextPredicate::parse("Terminal || vim_mode != insert").unwrap();
        assert!(p3.eval(&stack));

        let p4 = KeyBindingContextPredicate::parse("vim_mode == insert").unwrap();
        assert!(!p4.eval(&stack));

        assert!(KeyBindingContextPredicate::parse("Editor &&").is_err());
    }
}
