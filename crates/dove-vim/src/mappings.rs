//! User Vim mappings, configuration, key notation parsing (`<leader>` + compact Vim
//! notation + `keymap.jsonc` space-separated chords), and non-recursive `SendKeys`
//! parsing.
//!
//! 100% GPUI-free.

use dove_types::{KeyBindingContextPredicate, KeyContext, Keystroke, Modifiers};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{ClipboardOption, VimKey, VimKeyCode, VimMode, key::parse_angle_token};

/// Modal scope in which a [`VimMapping`] is active.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MappingMode {
    Normal,
    /// Applies to [`VimMode::Visual`], [`VimMode::VisualLine`], and [`VimMode::VisualBlock`].
    Visual,
    Insert,
    Operator,
}

impl MappingMode {
    /// True if this mapping mode applies while [`crate::VimEngine`] is in `mode`.
    pub const fn matches_vim_mode(self, mode: VimMode) -> bool {
        match self {
            Self::Normal => matches!(mode, VimMode::Normal),
            Self::Visual => matches!(mode, VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock),
            Self::Insert => matches!(mode, VimMode::Insert),
            Self::Operator => matches!(mode, VimMode::OperatorPending),
        }
    }

    /// Parse a mode key used in `settings.jsonc`'s `vim.map` or context predicates.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "normal" | "n" | "nmap" | "nnoremap" => Some(Self::Normal),
            "visual" | "visual_line" | "visual_block" | "v" | "x" | "vmap" | "vnoremap" | "xmap" | "xnoremap" => Some(Self::Visual),
            "insert" | "i" | "imap" | "inoremap" => Some(Self::Insert),
            "operator" | "operator_pending" | "o" | "omap" | "onoremap" => Some(Self::Operator),
            _ => None,
        }
    }
}

/// Right-hand side of a user [`VimMapping`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Rhs {
    /// Non-recursive (`noremap`) Vim key sequence executed directly against built-in Vim
    /// meanings without re-triggering any user mapping.
    Keys(Vec<VimKey>),
    /// Named command dispatched via [`crate::VimEffect::AppCommand`] (or handled directly
    /// for built-in `vim::*` commands such as `vim::NormalBefore`, `vim::Indent`,
    /// `vim::Outdent`, `vim::SendKeys`, `workspace::SendKeystrokes`).
    Action { id: String, args: Option<Value> },
    /// Custom Vim operator: enters `OperatorPending` waiting for any Vim motion,
    /// text object, or doubled operator key, expands for atomic spans, sets the editor
    /// selection to the operated range, and emits [`crate::VimEffect::AppCommand`] with
    /// `range: Some(range)`.
    Operator { action: String, args: Option<Value> },
}

/// One compiled user Vim mapping.
#[derive(Clone, Debug, PartialEq)]
pub struct VimMapping {
    pub mode: MappingMode,
    pub lhs: Vec<VimKey>,
    pub rhs: Rhs,
    pub context: Option<KeyBindingContextPredicate>,
}

impl VimMapping {
    pub fn new(mode: MappingMode, lhs: Vec<VimKey>, rhs: Rhs) -> Self {
        Self { mode, lhs, rhs, context: None }
    }

    pub fn with_context(mut self, context: Option<KeyBindingContextPredicate>) -> Self {
        self.context = context;
        self
    }

    /// Evaluate whether this mapping's optional context predicate holds against `stack`
    /// while the engine is in `mode`.
    ///
    /// Context predicates checking `vim_mode == visual` match all three visual modes
    /// (`Visual`, `VisualLine`, and `VisualBlock`), while explicit `vim_mode == visual_line`
    /// or `vim_mode == visual_block` predicates remain exact.
    pub fn matches_context(&self, stack: &[KeyContext], mode: VimMode) -> bool {
        let Some(pred) = &self.context else {
            return true;
        };
        if pred.eval(stack) {
            return true;
        }
        if matches!(mode, VimMode::VisualLine | VimMode::VisualBlock) && predicate_mentions_visual_mode(pred) {
            let mut visual_stack = stack.to_vec();
            if let Some(last) = visual_stack.last_mut() {
                last.set("vim_mode", "visual");
            }
            return pred.eval(&visual_stack);
        }
        false
    }
}

/// User-configurable Vim options shared across all Vim-enabled editors.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VimConfig {
    pub enabled: bool,
    pub leader: VimKey,
    pub clipboard: ClipboardOption,
    pub timeout_ms: u32,
    pub smartcase: bool,
    pub highlight_yank_ms: u32,
    pub use_regex_search: bool,
    pub relative_line_numbers: bool,
    pub scrolloff: usize,
}

impl Default for VimConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            leader: VimKey::char(' '),
            clipboard: ClipboardOption::System,
            timeout_ms: 300,
            smartcase: false,
            highlight_yank_ms: 300,
            use_regex_search: true,
            relative_line_numbers: false,
            scrolloff: 0,
        }
    }
}

/// Parse a user-configured leader key string such as `"<space>"`, `"space"`, `" "`, `","`, or `"\\"`.
pub fn parse_leader(input: &str) -> Result<VimKey, String> {
    if input == " " {
        return Ok(VimKey::char(' '));
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("leader key cannot be empty".to_owned());
    }
    let keys = parse_vim_lhs(trimmed, &VimKey::char(' '))?;
    if keys.len() != 1 {
        return Err(format!("leader key `{input}` must be a single key, got {} keys", keys.len()));
    }
    Ok(keys[0])
}

/// Parse a mapping left-hand side (`lhs`) into a sequence of [`VimKey`]s, expanding
/// `<leader>` with `leader`.
///
/// Supports BOTH:
/// - **Vim notation**: `"<leader>ff"`, `"<leader>s"`, `"<space>"`, `"<esc>"`, `"<cr>"`,
///   `"<enter>"`, `"<tab>"`, `"<bs>"`, `"<backspace>"`, `"<C-h>"`, `"<S-l>"`, `"<A-x>"`,
///   `"<M-x>"`, compact `"jk"`, `"zz"`, `"cp"`, `"go"`, `"/"`.
/// - **`keymap.jsonc` / Zed notation**: `"space f f"`, `"j k"`, `"shift-l"`, `"ctrl-h"`,
///   `"space shift-s"`, `"space /"`, `"backspace"`, `"tab"`, `"c p"`, `"/"`.
pub fn parse_vim_lhs(input: &str, leader: &VimKey) -> Result<Vec<VimKey>, String> {
    if input == " " {
        return Ok(vec![VimKey::char(' ')]);
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("mapping key sequence cannot be empty".to_owned());
    }

    // Space-separated token notation (e.g. `"space f f"`, `"j k"`, `"space shift-s"`, `"<leader> f f"`).
    if trimmed.chars().any(char::is_whitespace) {
        let mut out = Vec::new();
        for token in trimmed.split_whitespace() {
            if let Some(key) = parse_single_named_or_modified_token(token, leader)? {
                out.push(key);
            } else if token.starts_with('<') && token.ends_with('>') {
                out.extend(parse_compact_vim_sequence(token, leader)?);
            } else if token.chars().count() == 1 {
                let ch = token.chars().next().expect("checked single char");
                out.push(VimKey::char(ch));
            } else {
                return Err(format!("invalid key token `{token}` in `{input}`"));
            }
        }
        if out.is_empty() {
            return Err("mapping key sequence cannot be empty".to_owned());
        }
        return Ok(out);
    }

    // Single token with no whitespace: could be a named/modified keymap token (`"backspace"`,
    // `"shift-l"`, `"ctrl-h"`, `"space"`) or compact Vim notation (`"jk"`, `"<leader>ff"`, `"cp"`).
    if let Some(key) = parse_single_named_or_modified_token(trimmed, leader)? {
        return Ok(vec![key]);
    }
    parse_compact_vim_sequence(trimmed, leader)
}

/// Parse a non-recursive `SendKeys` / `workspace::SendKeystrokes` right-hand side sequence.
///
/// Supports BOTH space-separated token sequences (`"m z g g V G y ` z"`, `"f ( l c w"`)
/// AND compact Vim notation (`"f(lcw"`, `">gv"`, `"ggVGy`z"`, `"<esc>"`).
pub fn parse_send_keys(input: &str) -> Result<Vec<VimKey>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("SendKeys sequence cannot be empty".to_owned());
    }
    let space_leader = VimKey::char(' ');

    if trimmed.chars().any(char::is_whitespace) {
        let mut out = Vec::new();
        for token in trimmed.split_whitespace() {
            if let Some(key) = parse_single_named_or_modified_token(token, &space_leader)? {
                out.push(key);
            } else if token.chars().count() == 1 {
                let ch = token.chars().next().expect("checked single char");
                out.push(VimKey::char(ch));
            } else {
                out.extend(parse_compact_vim_sequence(token, &space_leader)?);
            }
        }
        if out.is_empty() {
            return Err("SendKeys sequence cannot be empty".to_owned());
        }
        return Ok(out);
    }

    if let Some(key) = parse_single_named_or_modified_token(trimmed, &space_leader)? {
        return Ok(vec![key]);
    }
    parse_compact_vim_sequence(trimmed, &space_leader)
}

/// Convert a command invocation (`id`, `args`) from `keymap.jsonc` into a Vim [`Rhs`].
pub fn rhs_from_command(id: &str, args: Option<Value>) -> Result<Rhs, String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("command ID cannot be empty".to_owned());
    }
    match trimmed {
        "vim::SendKeys" | "workspace::SendKeystrokes" => {
            let seq_str = args
                .as_ref()
                .and_then(|v| {
                    v.as_str().or_else(|| v.get("keys").and_then(Value::as_str)).or_else(|| v.get("keystrokes").and_then(Value::as_str))
                })
                .ok_or_else(|| format!("`{trimmed}` requires a keystroke string argument"))?;
            let keys = parse_send_keys(seq_str)?;
            Ok(Rhs::Keys(keys))
        }
        "vim::Operator" => {
            let (action, op_args) = match args {
                Some(Value::String(act)) if !act.trim().is_empty() => (act.trim().to_owned(), None),
                Some(Value::Object(mut obj)) => {
                    let act = obj
                        .remove("action")
                        .and_then(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                        .ok_or_else(|| "`vim::Operator` object requires a non-empty `action` field".to_owned())?;
                    let op_args = obj.remove("args").filter(|v| !v.is_null());
                    (act, op_args)
                }
                _ => return Err("`vim::Operator` requires an action string or `{ \"action\": ... }` argument".to_owned()),
            };
            Ok(Rhs::Operator { action, args: op_args })
        }
        _ => Ok(Rhs::Action { id: trimmed.to_owned(), args }),
    }
}

/// Parse a `settings.jsonc` `vim.map.<mode>` right-hand side value into an [`Rhs`].
///
/// Supported forms:
/// - `"dove::SaveFile"` / `"vim::NormalBefore"` (strings containing `::`) -> [`Rhs::Action`]
/// - `"f(lcw"` / `">gv"` / `"m z g g V G y ` z"` (plain key sequence strings) -> [`Rhs::Keys`]
/// - `["cmd::Id"]` or `["cmd::Id", args]` -> [`rhs_from_command`] (supports `vim::SendKeys`, `vim::Operator`, or any command)
/// - `{ "keys": "..." }` -> [`Rhs::Keys`]
/// - `{ "action": "cmd::Id", "args": ... }` -> [`Rhs::Action`]
/// - `{ "operator": "cmd::Id", "args": ... }` -> [`Rhs::Operator`]
pub fn parse_rhs_value(val: &Value) -> Result<Rhs, String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("mapping target cannot be empty".to_owned());
            }
            if trimmed.contains("::") && !trimmed.chars().any(char::is_whitespace) {
                rhs_from_command(trimmed, None)
            } else {
                Ok(Rhs::Keys(parse_send_keys(trimmed)?))
            }
        }
        Value::Array(items) => {
            if items.is_empty() || items.len() > 2 {
                return Err("array mapping target must be [\"command::Id\"] or [\"command::Id\", args]".to_owned());
            }
            let Some(id) = items[0].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return Err("first element of array mapping target must be a non-empty command ID string".to_owned());
            };
            let args = if items.len() == 2 && !items[1].is_null() { Some(items[1].clone()) } else { None };
            rhs_from_command(id, args)
        }
        Value::Object(obj) => {
            if let Some(keys) = obj.get("keys").and_then(Value::as_str) {
                return Ok(Rhs::Keys(parse_send_keys(keys)?));
            }
            if let Some(op) = obj.get("operator").and_then(Value::as_str) {
                let trimmed = op.trim();
                if trimmed.is_empty() {
                    return Err("operator action ID cannot be empty".to_owned());
                }
                let args = obj.get("args").filter(|v| !v.is_null()).cloned();
                return Ok(Rhs::Operator { action: trimmed.to_owned(), args });
            }
            if let Some(act) = obj.get("action").and_then(Value::as_str) {
                let args = obj.get("args").filter(|v| !v.is_null()).cloned();
                return rhs_from_command(act, args);
            }
            Err("object mapping target must specify `keys`, `action`, or `operator`".to_owned())
        }
        _ => Err("mapping target must be a string, [\"command::Id\", args], or object".to_owned()),
    }
}

/// Compile one mode table from `settings.jsonc`'s `vim.map.<mode>` into [`VimMapping`]s,
/// collecting non-destructive diagnostic strings for invalid entries while keeping all valid ones.
pub fn parse_vim_map_section(
    mode: MappingMode,
    map: &Map<String, Value>,
    leader: &VimKey,
    context: Option<KeyBindingContextPredicate>,
) -> (Vec<VimMapping>, Vec<String>) {
    let mut mappings = Vec::new();
    let mut diagnostics = Vec::new();
    for (lhs_raw, rhs_val) in map {
        if rhs_val.is_null() {
            continue;
        }
        let lhs = match parse_vim_lhs(lhs_raw, leader) {
            Ok(keys) => keys,
            Err(err) => {
                diagnostics.push(format!("vim.map ({lhs_raw}): {err}"));
                continue;
            }
        };
        let rhs = match parse_rhs_value(rhs_val) {
            Ok(rhs) => rhs,
            Err(err) => {
                diagnostics.push(format!("vim.map ({lhs_raw}): {err}"));
                continue;
            }
        };
        mappings.push(VimMapping::new(mode, lhs, rhs).with_context(context.clone()));
    }
    (mappings, diagnostics)
}

/// Compile an entire `vim.map` JSON object (`{ "normal": {...}, "visual": {...}, "insert": {...}, "operator": {...} }`).
pub fn compile_vim_map_object(map_obj: &Map<String, Value>, leader: &VimKey) -> (Vec<VimMapping>, Vec<String>) {
    let mut mappings = Vec::new();
    let mut diagnostics = Vec::new();
    for (mode_name, section_val) in map_obj {
        let Some(mode) = MappingMode::from_name(mode_name) else {
            diagnostics.push(format!("vim.map: unknown mode `{mode_name}` (expected normal, visual, insert, or operator)"));
            continue;
        };
        let Some(entries) = section_val.as_object() else {
            diagnostics.push(format!("vim.map.{mode_name}: expected an object mapping keys to targets"));
            continue;
        };
        let (sec_maps, sec_diags) = parse_vim_map_section(mode, entries, leader, None);
        mappings.extend(sec_maps);
        diagnostics.extend(sec_diags);
    }
    (mappings, diagnostics)
}

/// Determine which Vim [`MappingMode`](s) a `keymap.jsonc` `context` predicate targets.
///
/// Returns an empty `Vec` for non-Vim contexts (such as `"Workspace"`, `"Terminal"`,
/// or `"ProjectPanel && not_editing"`), which continue to be dispatched outside `dove-vim`.
pub fn mapping_modes_from_context(context: Option<&str>) -> Vec<MappingMode> {
    let Some(expr) = context.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let Ok(pred) = KeyBindingContextPredicate::parse(expr) else {
        return Vec::new();
    };
    mapping_modes_from_predicate(&pred)
}

/// Classify a parsed [`KeyBindingContextPredicate`] into target [`MappingMode`](s).
pub fn mapping_modes_from_predicate(pred: &KeyBindingContextPredicate) -> Vec<MappingMode> {
    let mut modes = Vec::new();
    collect_predicate_vim_modes(pred, false, &mut modes);
    if !modes.is_empty() {
        return modes;
    }
    if predicate_has_positive_ident(pred, "VimControl", false) {
        return vec![MappingMode::Normal, MappingMode::Visual, MappingMode::Operator];
    }
    Vec::new()
}

fn collect_predicate_vim_modes(pred: &KeyBindingContextPredicate, negated: bool, out: &mut Vec<MappingMode>) {
    match pred {
        KeyBindingContextPredicate::Equal(key, val) if !negated && key == "vim_mode" => {
            if let Some(mode) = MappingMode::from_name(val)
                && !out.contains(&mode)
            {
                out.push(mode);
            }
        }
        KeyBindingContextPredicate::Not(inner) => collect_predicate_vim_modes(inner, !negated, out),
        KeyBindingContextPredicate::And(a, b) | KeyBindingContextPredicate::Or(a, b) | KeyBindingContextPredicate::Descendant(a, b) => {
            collect_predicate_vim_modes(a, negated, out);
            collect_predicate_vim_modes(b, negated, out);
        }
        _ => {}
    }
}

fn predicate_has_positive_ident(pred: &KeyBindingContextPredicate, ident: &str, negated: bool) -> bool {
    match pred {
        KeyBindingContextPredicate::Identifier(name) => !negated && name == ident,
        KeyBindingContextPredicate::Not(inner) => predicate_has_positive_ident(inner, ident, !negated),
        KeyBindingContextPredicate::And(a, b) | KeyBindingContextPredicate::Or(a, b) | KeyBindingContextPredicate::Descendant(a, b) => {
            predicate_has_positive_ident(a, ident, negated) || predicate_has_positive_ident(b, ident, negated)
        }
        _ => false,
    }
}

fn predicate_mentions_visual_mode(pred: &KeyBindingContextPredicate) -> bool {
    match pred {
        KeyBindingContextPredicate::Equal(key, val) => key == "vim_mode" && val == "visual",
        KeyBindingContextPredicate::Not(inner) => predicate_mentions_visual_mode(inner),
        KeyBindingContextPredicate::And(a, b) | KeyBindingContextPredicate::Or(a, b) | KeyBindingContextPredicate::Descendant(a, b) => {
            predicate_mentions_visual_mode(a) || predicate_mentions_visual_mode(b)
        }
        _ => false,
    }
}

/// Try to parse a single token as a named key (`space`, `backspace`, `tab`, `escape`, `enter`,
/// `f1`..`f24`, etc.) or modifier-prefixed `keymap.jsonc` keystroke (`ctrl-h`, `shift-l`,
/// `alt-x`, `cmd-p`, `ctrl-shift-f`).
///
/// Returns:
/// - `Ok(Some(key))` if the token is a valid named or modified keystroke.
/// - `Ok(None)` if the token does not look like a named/modified keystroke (caller may try compact Vim notation).
/// - `Err(msg)` if the token starts with a modifier prefix (like `ctrl-` or `shift-`) but is malformed.
fn parse_single_named_or_modified_token(token: &str, leader: &VimKey) -> Result<Option<VimKey>, String> {
    let lower = token.to_ascii_lowercase();
    if lower == "leader" {
        return Ok(Some(*leader));
    }

    // Named unmodified keys from `keymap.jsonc` / Zed syntax.
    let named = match lower.as_str() {
        "space" => Some(VimKey::char(' ')),
        "escape" | "esc" => Some(VimKey::escape()),
        "enter" | "return" | "cr" => Some(VimKey::enter()),
        "tab" => Some(VimKey::tab()),
        "backspace" | "bs" => Some(VimKey::backspace()),
        "delete" | "del" => Some(VimKey::new(VimKeyCode::Delete, Modifiers::NONE)),
        "left" => Some(VimKey::new(VimKeyCode::Left, Modifiers::NONE)),
        "right" => Some(VimKey::new(VimKeyCode::Right, Modifiers::NONE)),
        "up" => Some(VimKey::new(VimKeyCode::Up, Modifiers::NONE)),
        "down" => Some(VimKey::new(VimKeyCode::Down, Modifiers::NONE)),
        "home" => Some(VimKey::new(VimKeyCode::Home, Modifiers::NONE)),
        "end" => Some(VimKey::new(VimKeyCode::End, Modifiers::NONE)),
        "pageup" | "page_up" => Some(VimKey::new(VimKeyCode::PageUp, Modifiers::NONE)),
        "pagedown" | "page_down" => Some(VimKey::new(VimKeyCode::PageDown, Modifiers::NONE)),
        key if key.starts_with('f') && key.len() >= 2 && key[1..].bytes().all(|b| b.is_ascii_digit()) => {
            if let Ok(n) = key[1..].parse::<u8>()
                && (1..=24).contains(&n)
            {
                Some(VimKey::new(VimKeyCode::F(n), Modifiers::NONE))
            } else {
                return Err(format!("invalid function key `{token}`"));
            }
        }
        _ => None,
    };
    if let Some(key) = named {
        return Ok(Some(key));
    }

    // Modifier-prefixed keymap.jsonc syntax (`ctrl-h`, `shift-l`, `alt-x`, `ctrl-shift-p`, etc.).
    if has_keymap_modifier_prefix(&lower) {
        let normalized = if let Some(rest) = lower.strip_prefix("secondary-") {
            if cfg!(target_os = "macos") { format!("cmd-{rest}") } else { format!("ctrl-{rest}") }
        } else {
            token.to_owned()
        };
        let ks = Keystroke::parse(&normalized).map_err(|_| format!("invalid keystroke `{token}`"))?;
        let vk = VimKey::from_keystroke(&ks).ok_or_else(|| format!("unsupported keystroke `{token}`"))?;
        return Ok(Some(vk));
    }

    Ok(None)
}

fn has_keymap_modifier_prefix(lower: &str) -> bool {
    const PREFIXES: &[&str] =
        &["ctrl-", "control-", "shift-", "alt-", "opt-", "option-", "meta-", "cmd-", "super-", "win-", "platform-", "secondary-"];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn parse_compact_vim_sequence(input: &str, leader: &VimKey) -> Result<Vec<VimKey>, String> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(close_rel) = input[i + 1..].find('>')
        {
            let token = &input[i + 1..i + 1 + close_rel];
            if token.eq_ignore_ascii_case("leader") {
                out.push(*leader);
                i += close_rel + 2;
                continue;
            }
            if let Some(parsed) = parse_angle_token(token) {
                out.push(parsed);
                i += close_rel + 2;
                continue;
            }
            return Err(format!("invalid Vim key notation `<{token}>`"));
        }
        let ch = input[i..].chars().next().expect("valid UTF-8 char");
        out.push(VimKey::char(ch));
        i += ch.len_utf8();
    }
    if out.is_empty() {
        return Err("empty Vim key sequence".to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use dove_types::{KeyBindingContextPredicate, KeyContext, Modifiers};
    use serde_json::json;

    use super::*;
    use crate::{AtomicSpan, EditorBuffer, FeedResult, StringBuffer, SyntaxObjectKind, VimEffect, VimEngine, VimShared};

    fn feed_seq(engine: &mut VimEngine, buf: &mut StringBuffer, shared: &mut VimShared, keys: &[VimKey]) -> Vec<VimEffect> {
        let mut all = Vec::new();
        for &k in keys {
            let (_, eff) = engine.feed_key(k, buf, shared);
            buf.apply_effects(&eff);
            all.extend(eff);
        }
        all
    }

    #[test]
    fn parses_vim_notation_and_keymap_jsonc_notation_with_leader() {
        let space = VimKey::char(' ');
        let comma = VimKey::char(',');

        assert_eq!(parse_leader("<space>").unwrap(), space);
        assert_eq!(parse_leader("space").unwrap(), space);
        assert_eq!(parse_leader(" ").unwrap(), space);
        assert_eq!(parse_leader(",").unwrap(), comma);

        // Vim notation
        assert_eq!(parse_vim_lhs("<leader>ff", &space).unwrap(), vec![space, VimKey::char('f'), VimKey::char('f')]);
        assert_eq!(parse_vim_lhs("<leader>s", &comma).unwrap(), vec![comma, VimKey::char('s')]);
        assert_eq!(parse_vim_lhs("jk", &space).unwrap(), vec![VimKey::char('j'), VimKey::char('k')]);
        assert_eq!(parse_vim_lhs("zz", &space).unwrap(), vec![VimKey::char('z'), VimKey::char('z')]);
        assert_eq!(parse_vim_lhs("cp", &space).unwrap(), vec![VimKey::char('c'), VimKey::char('p')]);
        assert_eq!(parse_vim_lhs("go", &space).unwrap(), vec![VimKey::char('g'), VimKey::char('o')]);
        assert_eq!(parse_vim_lhs("<esc>", &space).unwrap(), vec![VimKey::escape()]);
        assert_eq!(parse_vim_lhs("<cr>", &space).unwrap(), vec![VimKey::enter()]);
        assert_eq!(parse_vim_lhs("<enter>", &space).unwrap(), vec![VimKey::enter()]);
        assert_eq!(parse_vim_lhs("<tab>", &space).unwrap(), vec![VimKey::tab()]);
        assert_eq!(parse_vim_lhs("<bs>", &space).unwrap(), vec![VimKey::backspace()]);
        assert_eq!(parse_vim_lhs("<backspace>", &space).unwrap(), vec![VimKey::backspace()]);
        assert_eq!(parse_vim_lhs("<C-h>", &space).unwrap(), vec![VimKey::ctrl('h')]);
        assert_eq!(parse_vim_lhs("<S-l>", &space).unwrap(), vec![VimKey::char('L')]);
        assert_eq!(
            parse_vim_lhs("<A-x>", &space).unwrap(),
            vec![VimKey::new(VimKeyCode::Char('x'), Modifiers { alt: true, ..Modifiers::NONE })]
        );
        assert_eq!(
            parse_vim_lhs("<M-x>", &space).unwrap(),
            vec![VimKey::new(VimKeyCode::Char('x'), Modifiers { alt: true, ..Modifiers::NONE })]
        );

        // Zed / keymap.jsonc notation — canonical equality with Vim notation!
        assert_eq!(parse_vim_lhs("space f f", &space).unwrap(), parse_vim_lhs("<leader>ff", &space).unwrap());
        assert_eq!(parse_vim_lhs("j k", &space).unwrap(), parse_vim_lhs("jk", &space).unwrap());
        assert_eq!(parse_vim_lhs("shift-l", &space).unwrap(), parse_vim_lhs("<S-l>", &space).unwrap());
        assert_eq!(parse_vim_lhs("ctrl-h", &space).unwrap(), parse_vim_lhs("<C-h>", &space).unwrap());
        assert_eq!(parse_vim_lhs("space shift-s", &space).unwrap(), vec![space, VimKey::char('S')]);
        assert_eq!(parse_vim_lhs("space /", &space).unwrap(), vec![space, VimKey::char('/')]);
        assert_eq!(parse_vim_lhs("backspace", &space).unwrap(), vec![VimKey::backspace()]);
        assert_eq!(parse_vim_lhs("tab", &space).unwrap(), vec![VimKey::tab()]);
        assert_eq!(parse_vim_lhs("c p", &space).unwrap(), vec![VimKey::char('c'), VimKey::char('p')]);
        assert_eq!(parse_vim_lhs("/", &space).unwrap(), vec![VimKey::char('/')]);

        // SendKeys parser accepts BOTH space-separated tokens and compact Vim notation.
        assert_eq!(parse_send_keys("m z g g V G y ` z").unwrap(), parse_send_keys("mzggVGy`z").unwrap());
        assert_eq!(parse_send_keys("f ( l c w").unwrap(), parse_send_keys("f(lcw").unwrap());
        assert_eq!(parse_send_keys(">gv").unwrap(), vec![VimKey::char('>'), VimKey::char('g'), VimKey::char('v')]);

        // Invalid keys fail cleanly.
        assert!(parse_vim_lhs("", &space).is_err());
        assert!(parse_vim_lhs("<bogus>", &space).is_err());
        assert!(parse_vim_lhs("ctrl-", &space).is_err());
        assert!(parse_vim_lhs("space bogus_key", &space).is_err());
    }

    #[test]
    fn resolution_order_overrides_builtins_and_preserves_app_chord_fallthrough() {
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("hello world");
        let mut shared = VimShared::new();
        let leader = shared.config.leader;

        shared.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("zz", &leader).unwrap(),
            Rhs::Action { id: "dove::CloseWindow".into(), args: None },
        ));
        shared.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("shift-l", &leader).unwrap(),
            Rhs::Action { id: "dove::NextTab".into(), args: None },
        ));
        shared.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("shift-h", &leader).unwrap(),
            Rhs::Action { id: "dove::PreviousTab".into(), args: None },
        ));
        shared.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("/", &leader).unwrap(),
            Rhs::Action { id: "dove::FindInFile".into(), args: None },
        ));

        // User mapping overrides built-in `L` / `H` / `/` / `zz`.
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('L')]);
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('H')]);
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('/')]);
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('z'), VimKey::char('z')]);

        let actions: Vec<&str> = buf.app_commands.iter().map(|(a, _, _)| a.as_str()).collect();
        assert_eq!(actions, vec!["dove::NextTab", "dove::PreviousTab", "dove::FindInFile", "dove::CloseWindow"]);

        // Built-in Vim still works for unmapped keys (`w` moves to `world`).
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('w')]);
        assert_eq!(buf.cursor(), 6);

        // Unmapped app chord (`Ctrl+K`) falls through cleanly as Unhandled.
        let (res, eff) = engine.feed_key(VimKey::ctrl('k'), &buf, &mut shared);
        assert_eq!(res, FeedResult::Unhandled);
        assert!(eff.is_empty());
    }

    #[test]
    fn non_recursive_send_keys_macros_and_reselect_indent() {
        let mut engine = VimEngine::new();
        let mut shared = VimShared::new();
        let leader = shared.config.leader;

        // Non-recursion proof: `a -> b`, `b -> c`. Pressing `a` runs built-in `b` (word backward), NOT `c`!
        shared.add_mapping(VimMapping::new(MappingMode::Normal, vec![VimKey::char('a')], Rhs::Keys(vec![VimKey::char('b')])));
        shared.add_mapping(VimMapping::new(
            MappingMode::Normal,
            vec![VimKey::char('b')],
            Rhs::Action { id: "should::NeverFire".into(), args: None },
        ));
        let mut buf = StringBuffer::new("alpha beta").with_cursor(7);
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('a')]);
        assert_eq!(buf.cursor(), 6, "`a` ran built-in `b` (word backward) without recursing into `b` mapping");
        assert!(buf.app_commands.is_empty());

        // `space y g` -> `"m z g g V G y ` z"` yanks entire multi-line buffer AND restores exact cursor!
        let mut shared2 = VimShared::new();
        shared2.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("space y g", &leader).unwrap(),
            Rhs::Keys(parse_send_keys("m z g g V G y ` z").unwrap()),
        ));
        let mut buf2 = StringBuffer::new("alpha\nbeta\ngamma").with_cursor(8); // 't' in beta
        feed_seq(&mut engine, &mut buf2, &mut shared2, &parse_vim_lhs("space y g", &leader).unwrap());
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(buf2.cursor(), 8);
        assert_eq!(shared2.register('"').unwrap().text, "alpha\nbeta\ngamma\n");
        assert_eq!(buf2.system_clipboard.as_deref(), Some("alpha\nbeta\ngamma\n"));

        // `c p` -> `"f ( l c w"` jumps to `(` and changes the word after it!
        shared2.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("c p", &leader).unwrap(),
            Rhs::Keys(parse_send_keys("f ( l c w").unwrap()),
        ));
        let mut buf3 = StringBuffer::new("call(old_arg, other)");
        feed_seq(&mut engine, &mut buf3, &mut shared2, &parse_vim_lhs("c p", &leader).unwrap());
        assert_eq!(engine.mode(), VimMode::Insert);
        assert_eq!(buf3.text, "call(, other)");
        assert_eq!(buf3.cursor(), 5);

        // `>` in Visual mode mapped to `">gv"` indents AND reselects!
        let mut engine4 = VimEngine::new();
        let mut shared4 = VimShared::new();
        shared4.add_mapping(VimMapping::new(MappingMode::Visual, vec![VimKey::char('>')], Rhs::Keys(parse_send_keys(">gv").unwrap())));
        let mut buf4 = StringBuffer::new("one\ntwo\nthree");
        feed_seq(&mut engine4, &mut buf4, &mut shared4, &[VimKey::char('V'), VimKey::char('j')]);
        assert_eq!(engine4.mode(), VimMode::VisualLine);
        feed_seq(&mut engine4, &mut buf4, &mut shared4, &[VimKey::char('>')]);
        assert_eq!(buf4.text, "    one\n    two\nthree");
        assert_eq!(engine4.mode(), VimMode::VisualLine);
        assert_eq!(buf4.selections[0], 0..16);
    }

    #[test]
    fn prefix_ambiguity_and_timeout_ms_fallback_insert_and_normal() {
        let leader = VimKey::char(' ');
        let mut shared = VimShared::new();
        shared.config.timeout_ms = 250;
        shared.add_mapping(VimMapping::new(
            MappingMode::Insert,
            parse_vim_lhs("j k", &leader).unwrap(),
            Rhs::Action { id: "vim::NormalBefore".into(), args: None },
        ));
        shared.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("c p", &leader).unwrap(),
            Rhs::Keys(parse_send_keys("f ( l c w").unwrap()),
        ));

        // 1. Insert mode: `j` then `k` before timeout -> Normal mode with ZERO `j` inserted!
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("hello").with_cursor(5);
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('a')]);
        assert_eq!(engine.mode(), VimMode::Insert);

        let (r1, e1) = engine.feed_key(VimKey::char('j'), &buf, &mut shared);
        assert_eq!(r1, FeedResult::Handled);
        assert_eq!(e1, vec![VimEffect::ArmTimeout { ms: 250 }]);
        assert_eq!(buf.text, "hello");

        let (r2, e2) = engine.feed_key(VimKey::char('k'), &buf, &mut shared);
        assert_eq!(r2, FeedResult::Handled);
        buf.apply_effects(&e2);
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(buf.text, "hello", "jk must NOT leave a stray `j` in the buffer");

        // 2. Insert mode: `j` then timeout expires -> inserts `"j"` and stays in Insert mode!
        let mut buf2 = StringBuffer::new("hi").with_cursor(2);
        let mut engine2 = VimEngine::new();
        feed_seq(&mut engine2, &mut buf2, &mut shared, &[VimKey::char('a')]);
        let (r1, e1) = engine2.feed_key(VimKey::char('j'), &buf2, &mut shared);
        assert_eq!(r1, FeedResult::Handled);
        assert_eq!(e1, vec![VimEffect::ArmTimeout { ms: 250 }]);
        let mut out = Vec::new();
        assert_eq!(engine2.on_timeout(&buf2, &mut shared, &mut out), FeedResult::Handled);
        buf2.apply_effects(&out);
        assert_eq!(engine2.mode(), VimMode::Insert);
        assert_eq!(buf2.text, "hij");
        assert_eq!(buf2.cursor(), 3);

        // 3. Insert mode: `j` then `x` before timeout -> inserts `"jx"` and stays in Insert mode!
        let mut buf3 = StringBuffer::new("");
        let mut engine3 = VimEngine::new();
        feed_seq(&mut engine3, &mut buf3, &mut shared, &[VimKey::char('i')]);
        let (r1, _) = engine3.feed_key(VimKey::char('j'), &buf3, &mut shared);
        assert_eq!(r1, FeedResult::Handled);
        let (r2, e2) = engine3.feed_key(VimKey::char('x'), &buf3, &mut shared);
        assert_eq!(r2, FeedResult::Handled);
        buf3.apply_effects(&e2);
        assert_eq!(engine3.mode(), VimMode::Insert);
        assert_eq!(buf3.text, "jx");

        // 4. Insert mode: `j` then `j` then `k` -> inserts `"j"` and exits to Normal mode!
        let mut buf4 = StringBuffer::new("");
        let mut engine4 = VimEngine::new();
        feed_seq(&mut engine4, &mut buf4, &mut shared, &[VimKey::char('i')]);
        feed_seq(&mut engine4, &mut buf4, &mut shared, &[VimKey::char('j'), VimKey::char('j'), VimKey::char('k')]);
        assert_eq!(engine4.mode(), VimMode::Normal);
        assert_eq!(buf4.text, "j");

        // 5. Normal mode: `c` then `p` -> `f ( l c w`; `c` then `w` -> built-in `cw`!
        let mut buf5 = StringBuffer::new("foo(bar)");
        let mut engine5 = VimEngine::new();
        feed_seq(&mut engine5, &mut buf5, &mut shared, &[VimKey::char('c'), VimKey::char('p')]);
        assert_eq!(engine5.mode(), VimMode::Insert);
        assert_eq!(buf5.text, "foo()");

        let mut buf6 = StringBuffer::new("hello world");
        let mut engine6 = VimEngine::new();
        feed_seq(&mut engine6, &mut buf6, &mut shared, &[VimKey::char('c'), VimKey::char('w')]);
        assert_eq!(engine6.mode(), VimMode::Insert);
        assert_eq!(buf6.text, " world");
    }

    #[test]
    fn custom_operator_mapping_works_with_motions_text_objects_doubled_and_atomic_spans() {
        let mut shared = VimShared::new();
        let leader = shared.config.leader;
        shared.add_mapping(VimMapping::new(
            MappingMode::Normal,
            parse_vim_lhs("go", &leader).unwrap(),
            Rhs::Operator { action: "dove::AskAgentAboutSelection".into(), args: None },
        ));

        // `goip` (inner paragraph)
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("line one\nline two\n\npara two").with_cursor(2);
        feed_seq(&mut engine, &mut buf, &mut shared, &parse_vim_lhs("goip", &leader).unwrap());
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(buf.app_commands.len(), 1);
        assert_eq!(buf.app_commands[0].0, "dove::AskAgentAboutSelection");
        assert_eq!(buf.app_commands[0].2, Some(0..18));
        assert_eq!(buf.selections[0], 0..18);

        // `gow` (word motion)
        let mut buf2 = StringBuffer::new("hello world");
        feed_seq(&mut engine, &mut buf2, &mut shared, &parse_vim_lhs("gow", &leader).unwrap());
        assert_eq!(buf2.app_commands[0].2, Some(0..6));

        // `go2j` (count + linewise vertical motion)
        let mut buf3 = StringBuffer::new("a\nb\nc\nd");
        feed_seq(&mut engine, &mut buf3, &mut shared, &parse_vim_lhs("go2j", &leader).unwrap());
        assert_eq!(buf3.app_commands[0].2, Some(0..6));

        // `goo` (doubled operator -> current line)
        let mut buf4 = StringBuffer::new("first\nsecond\nthird").with_cursor(7);
        feed_seq(&mut engine, &mut buf4, &mut shared, &parse_vim_lhs("goo", &leader).unwrap());
        assert_eq!(buf4.app_commands[0].2, Some(6..13));

        // `goaf` (syntax function text object)
        let src = "fn add() { 1 }\nfn sub() {}";
        let mut buf5 = StringBuffer::new(src).with_cursor(5).with_syntax_range(SyntaxObjectKind::Function, false, 0..14);
        feed_seq(&mut engine, &mut buf5, &mut shared, &parse_vim_lhs("goaf", &leader).unwrap());
        assert_eq!(buf5.app_commands[0].2, Some(0..14));

        // Atomic span expansion on custom operator (`gow` crossing into chip expands atomically).
        let mut buf6 = StringBuffer::new("Fix @src/main.rs now").with_cursor(4).with_atomic_spans(vec![AtomicSpan::new(4..16)]);
        feed_seq(&mut engine, &mut buf6, &mut shared, &parse_vim_lhs("gow", &leader).unwrap());
        let range = buf6.app_commands[0].2.clone().unwrap();
        assert!(range.start <= 4 && range.end >= 16, "operator range must cover atomic span: {range:?}");
    }

    #[test]
    fn visual_mapping_with_context_predicate_matches_visual_line_and_block() {
        let mut engine = VimEngine::new();
        let mut shared = VimShared::new();
        let leader = shared.config.leader;
        let pred = KeyBindingContextPredicate::parse("Editor && vim_mode == visual").unwrap();
        shared.add_mapping(
            VimMapping::new(
                MappingMode::Visual,
                parse_vim_lhs("space /", &leader).unwrap(),
                Rhs::Action { id: "dove::ToggleComments".into(), args: None },
            )
            .with_context(Some(pred)),
        );

        let mut buf = StringBuffer::new("one\ntwo\nthree");
        // Enter VisualLine (`V`) and press `space /`.
        feed_seq(&mut engine, &mut buf, &mut shared, &[VimKey::char('V')]);
        assert_eq!(engine.mode(), VimMode::VisualLine);

        let mut ctx = KeyContext::new();
        ctx.add("Editor");
        ctx.add("VimControl");
        ctx.set("vim_mode", "visual_line");
        let (_, e1) = engine.feed_key_in_context(VimKey::char(' '), &buf, &mut shared, &[ctx.clone()]);
        assert_eq!(e1, vec![VimEffect::ArmTimeout { ms: 300 }]);
        let (r2, e2) = engine.feed_key_in_context(VimKey::char('/'), &buf, &mut shared, &[ctx]);
        assert_eq!(r2, FeedResult::Handled);
        buf.apply_effects(&e2);
        assert_eq!(buf.app_commands.len(), 1);
        assert_eq!(buf.app_commands[0].0, "dove::ToggleComments");
    }

    #[test]
    fn vim_map_compiler_collects_diagnostics_and_loads_valid_entries() {
        let val = json!({
            "normal": {
                "<leader>ff": "dove::FileFinder",
                "<bogus>": "dove::SaveFile",
                "cp": ["vim::SendKeys", "f ( l c w"],
                "go": ["vim::Operator", "dove::AskAgentAboutSelection"],
                "bad_rhs": 12345
            },
            "insert": {
                "jk": "vim::NormalBefore"
            },
            "unknown_mode": {
                "x": "dove::CloseFile"
            }
        });
        let (maps, diags) = compile_vim_map_object(val.as_object().unwrap(), &VimKey::char(' '));
        assert_eq!(maps.len(), 4, "all 4 valid mappings must load despite errors");
        assert_eq!(diags.len(), 3, "expected 3 diagnostics, got: {diags:?}");
    }
}
