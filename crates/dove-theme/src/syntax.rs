//! Full tree-sitter / TextMate syntax theme with O(1) style IDs and longest
//! dot-prefix scope fallback.
//!
//! 100% GPUI-free: stores [`dove_types::HighlightStyle`] values indexed by
//! capture scope name (e.g. `"function.method.call"` -> `"function.method"` ->
//! `"function"`).

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail};
use dove_types::{FontStyle, FontWeight, HighlightStyle, Hsla, Rgba, UnderlineStyle};
use serde_json::{Map, Value};

use crate::{palette::SyntaxPalette, refine::Refineable};

/// Full syntax highlight theme mapping dotted capture scopes to O(1) `u32`
/// style IDs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyntaxTheme {
    /// Capture name (e.g. `"function.method"`) -> index into [`Self::styles`].
    pub captures: BTreeMap<String, usize>,
    /// Flat style table indexed by style ID (`u32`) for O(1) rendering lookups.
    pub styles: Vec<HighlightStyle>,
}

impl SyntaxTheme {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or update `scope` with `style`, returning its stable `u32` ID.
    pub fn insert(&mut self, scope: impl Into<String>, style: HighlightStyle) -> u32 {
        let key = scope.into();
        if let Some(&idx) = self.captures.get(&key) {
            self.styles[idx] = style;
            return idx as u32;
        }
        let idx = self.styles.len();
        self.styles.push(style);
        self.captures.insert(key, idx);
        idx as u32
    }

    /// Resolve a dotted capture name using longest dot-prefix fallback:
    /// `"function.method.call"` -> `"function.method"` -> `"function"`.
    pub fn resolve_id(&self, scope: &str) -> Option<u32> {
        let mut current = scope.trim();
        while !current.is_empty() {
            if let Some(&idx) = self.captures.get(current) {
                return Some(idx as u32);
            }
            match current.rfind('.') {
                Some(dot) => current = &current[..dot],
                None => break,
            }
        }
        None
    }

    /// O(1) style lookup by an ID returned from [`Self::resolve_id`].
    #[inline]
    pub fn style_by_id(&self, id: u32) -> Option<HighlightStyle> {
        self.styles.get(id as usize).copied()
    }

    /// Resolve a capture name to its [`HighlightStyle`] using longest
    /// dot-prefix fallback.
    pub fn style(&self, scope: &str) -> Option<HighlightStyle> {
        self.resolve_id(scope).and_then(|id| self.style_by_id(id))
    }

    /// Iterate over all `(scope, style)` entries in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, HighlightStyle)> {
        self.captures.iter().filter_map(|(k, &idx)| self.styles.get(idx).copied().map(|st| (k.as_str(), st)))
    }

    /// Build a complete default [`SyntaxTheme`] from a theme's core
    /// [`SyntaxPalette`] and foreground/surface context.
    ///
    /// Sub-scopes (`variable.parameter`, `property`, `operator`,
    /// `punctuation.bracket`, `punctuation.delimiter`, `comment.doc`,
    /// `type.builtin`, etc.) derive distinct, perceptually harmonious colors in
    /// OKLab rather than collapsing onto plain `text`.
    pub fn from_palette_colors(syn: &SyntaxPalette, panel_bg: Hsla, text: Hsla, text_muted: Hsla, link: Hsla, accent: Hsla) -> Self {
        let fg_style = |color: Hsla| HighlightStyle { color: Some(color), ..HighlightStyle::default() };

        let bg_rgba = panel_bg.to_rgba();
        let text_rgba = text.to_rgba();
        let muted_rgba = text_muted.to_rgba();
        let kw_rgba = syn.keyword.to_rgba();
        let fn_rgba = syn.function.to_rgba();
        let ty_rgba = syn.type_.to_rgba();
        let num_rgba = syn.number.to_rgba();
        let str_rgba = syn.string.to_rgba();
        let punct_rgba = syn.punctuation.to_rgba();

        // Derive harmonious, readable secondary syntax scopes in OKLab.
        let derive_fg = |base: Rgba, target: Rgba, mix: f32| -> Hsla { base.mix_oklab(target, mix).ensure_contrast(bg_rgba, 4.5).into() };

        let operator_color = derive_fg(kw_rgba, text_rgba, 0.35);
        let property_color = derive_fg(ty_rgba, text_rgba, 0.35);
        let variable_color = text;
        let variable_param_color = derive_fg(num_rgba, text_rgba, 0.42);
        let variable_builtin_color = derive_fg(kw_rgba, fn_rgba, 0.35);
        let punct_bracket_color = derive_fg(punct_rgba, muted_rgba, 0.25);
        let punct_delim_color = derive_fg(punct_rgba, muted_rgba, 0.40);
        let punct_special_color = derive_fg(kw_rgba, punct_rgba, 0.30);
        let comment_doc_color = derive_fg(syn.comment.to_rgba(), text_rgba, 0.22);
        let string_escape_color = derive_fg(ty_rgba, kw_rgba, 0.25);
        let string_regex_color = derive_fg(str_rgba, num_rgba, 0.35);
        let function_method_color = derive_fg(fn_rgba, ty_rgba, 0.12);
        let type_builtin_color = derive_fg(ty_rgba, kw_rgba, 0.18);
        let preproc_color = derive_fg(kw_rgba, syn.attribute.to_rgba(), 0.45);
        let variant_color = derive_fg(syn.constant.to_rgba(), ty_rgba, 0.30);

        let mut theme = Self::new();
        theme.insert("attribute", fg_style(syn.attribute));
        theme.insert("boolean", fg_style(syn.constant));
        theme.insert("comment", HighlightStyle { color: Some(syn.comment), font_style: Some(FontStyle::Italic), ..Default::default() });
        theme.insert(
            "comment.doc",
            HighlightStyle { color: Some(comment_doc_color), font_style: Some(FontStyle::Italic), ..Default::default() },
        );
        theme.insert("constant", fg_style(syn.constant));
        theme.insert("constant.builtin", fg_style(syn.constant));
        theme.insert("constructor", fg_style(syn.type_));
        theme.insert("embedded", fg_style(text));
        theme.insert("emphasis", HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() });
        theme.insert("emphasis.strong", HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() });
        theme.insert("enum", fg_style(syn.type_));
        theme.insert("function", fg_style(syn.function));
        theme.insert("function.builtin", fg_style(syn.function));
        theme.insert("function.macro", fg_style(preproc_color));
        theme.insert("function.method", fg_style(function_method_color));
        theme.insert("hint", fg_style(text_muted));
        theme.insert("keyword", fg_style(syn.keyword));
        theme.insert("keyword.control", fg_style(syn.keyword));
        theme.insert("keyword.operator", fg_style(operator_color));
        theme.insert("keyword.return", fg_style(syn.keyword));
        theme.insert("label", fg_style(syn.keyword));
        theme.insert(
            "link_text",
            HighlightStyle { color: Some(link), underline: Some(UnderlineStyle { color: Some(link), wavy: false }), ..Default::default() },
        );
        theme.insert("link_uri", fg_style(link));
        theme.insert("number", fg_style(syn.number));
        theme.insert("operator", fg_style(operator_color));
        theme.insert("predictive", fg_style(text_muted));
        theme.insert("preproc", fg_style(preproc_color));
        theme.insert("primary", fg_style(accent));
        theme.insert("property", fg_style(property_color));
        theme.insert("punctuation", fg_style(syn.punctuation));
        theme.insert("punctuation.bracket", fg_style(punct_bracket_color));
        theme.insert("punctuation.delimiter", fg_style(punct_delim_color));
        theme.insert("punctuation.list_marker", fg_style(syn.keyword));
        theme.insert("punctuation.special", fg_style(punct_special_color));
        theme.insert("string", fg_style(syn.string));
        theme.insert("string.escape", fg_style(string_escape_color));
        theme.insert("string.regex", fg_style(string_regex_color));
        theme.insert("string.special", fg_style(syn.number));
        theme.insert("string.special.symbol", fg_style(syn.number));
        theme.insert("tag", fg_style(syn.tag));
        theme.insert("tag.doctype", fg_style(preproc_color));
        theme.insert("text.code.span", fg_style(syn.string));
        theme.insert("text.literal", fg_style(syn.string));
        theme.insert("title", HighlightStyle { color: Some(syn.title), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() });
        theme.insert("type", fg_style(syn.type_));
        theme.insert("type.builtin", fg_style(type_builtin_color));
        theme.insert("variable", fg_style(variable_color));
        theme.insert("variable.builtin", fg_style(variable_builtin_color));
        theme.insert("variable.parameter", fg_style(variable_param_color));
        theme.insert("variable.special", fg_style(variable_builtin_color));
        theme.insert("variant", fg_style(variant_color));
        theme
    }
}

/// Partial override for a single syntax scope entry.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SyntaxStyleOverride {
    pub color: Option<Hsla>,
    pub background_color: Option<Hsla>,
    pub font_weight: Option<FontWeight>,
    pub font_style: Option<FontStyle>,
    pub underline: Option<UnderlineStyle>,
    pub strikethrough: Option<bool>,
    pub fade_out: Option<f32>,
}

impl SyntaxStyleOverride {
    pub fn from_color(color: Hsla) -> Self {
        Self { color: Some(color), ..Self::default() }
    }

    pub fn to_highlight_style(self) -> HighlightStyle {
        HighlightStyle {
            color: self.color,
            background_color: self.background_color,
            font_weight: self.font_weight,
            font_style: self.font_style,
            underline: self.underline,
            strikethrough: self.strikethrough.unwrap_or(false),
            fade_out: self.fade_out,
        }
    }

    pub fn apply_to(self, style: &mut HighlightStyle) {
        if let Some(c) = self.color {
            style.color = Some(c);
        }
        if let Some(bg) = self.background_color {
            style.background_color = Some(bg);
        }
        if let Some(w) = self.font_weight {
            style.font_weight = Some(w);
        }
        if let Some(fs) = self.font_style {
            style.font_style = Some(fs);
        }
        if let Some(ul) = self.underline {
            style.underline = Some(ul);
        }
        if let Some(st) = self.strikethrough {
            style.strikethrough = st;
        }
        if let Some(fade) = self.fade_out {
            style.fade_out = Some(fade);
        }
    }
}

/// Partial refinement layer for [`SyntaxTheme`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyntaxThemeOverride {
    pub entries: BTreeMap<String, SyntaxStyleOverride>,
}

impl SyntaxThemeOverride {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn merge_from(&mut self, other: Self) {
        for (scope, over) in other.entries {
            self.entries
                .entry(scope)
                .and_modify(|dst| {
                    if over.color.is_some() {
                        dst.color = over.color;
                    }
                    if over.background_color.is_some() {
                        dst.background_color = over.background_color;
                    }
                    if over.font_weight.is_some() {
                        dst.font_weight = over.font_weight;
                    }
                    if over.font_style.is_some() {
                        dst.font_style = over.font_style;
                    }
                    if over.underline.is_some() {
                        dst.underline = over.underline;
                    }
                    if over.strikethrough.is_some() {
                        dst.strikethrough = over.strikethrough;
                    }
                    if over.fade_out.is_some() {
                        dst.fade_out = over.fade_out;
                    }
                })
                .or_insert(over);
        }
    }
}

impl Refineable for SyntaxTheme {
    type Refinement = SyntaxThemeOverride;

    fn refine(&mut self, refinement: &Self::Refinement) {
        for (scope, over) in &refinement.entries {
            if let Some(&idx) = self.captures.get(scope) {
                over.apply_to(&mut self.styles[idx]);
            } else {
                // Inherit parent prefix style if present so e.g. setting only
                // `font_style: "italic"` on `"function.method"` keeps `"function"`'s color.
                let mut base = scope.rfind('.').and_then(|dot| self.style(&scope[..dot])).unwrap_or_default();
                over.apply_to(&mut base);
                self.insert(scope.clone(), base);
            }
        }
    }
}

/// Parse a `"syntax"` JSON object where each value is either a hex color string
/// (`"#a3b5ff"`) or a rich style object (`{ color, background_color, font_style,
/// font_weight, underline, strikethrough }`).
pub fn parse_syntax_theme_override(map: &Map<String, Value>) -> Result<SyntaxThemeOverride> {
    let mut entries = BTreeMap::new();
    for (raw_key, val) in map {
        if val.is_null() {
            continue;
        }
        let scope = if raw_key == "type_" { "type".to_owned() } else { raw_key.clone() };
        let parsed = parse_syntax_style_value(val, &scope)?;
        entries.insert(scope, parsed);
    }
    Ok(SyntaxThemeOverride { entries })
}

fn parse_hex(val: &Value, field: &str) -> Result<Hsla> {
    let Some(s) = val.as_str() else {
        bail!("syntax token {field:?} must be a hex color string");
    };
    let rgba = Rgba::from_hex(s).with_context(|| format!("invalid color for syntax.{field}: {s:?}"))?;
    Ok(rgba.into())
}

pub fn parse_font_style(val: &Value, field: &str) -> Result<FontStyle> {
    let Some(s) = val.as_str() else {
        bail!("syntax.{field}.font_style must be a string (\"normal\" | \"italic\" | \"oblique\")");
    };
    match s.trim().to_ascii_lowercase().as_str() {
        "normal" | "" => Ok(FontStyle::Normal),
        "italic" => Ok(FontStyle::Italic),
        "oblique" => Ok(FontStyle::Oblique),
        other => bail!("invalid font_style {other:?} for syntax.{field}"),
    }
}

pub fn parse_font_weight(val: &Value, field: &str) -> Result<FontWeight> {
    if let Some(n) = val.as_f64().filter(|n| n.is_finite()) {
        return Ok(FontWeight((n as f32).clamp(100.0, 900.0)));
    }
    if let Some(s) = val.as_str() {
        return match s.trim().to_ascii_lowercase().as_str() {
            "thin" => Ok(FontWeight::THIN),
            "extralight" | "extra_light" => Ok(FontWeight::EXTRA_LIGHT),
            "light" => Ok(FontWeight::LIGHT),
            "normal" | "regular" => Ok(FontWeight::NORMAL),
            "medium" => Ok(FontWeight::MEDIUM),
            "semibold" | "semi_bold" => Ok(FontWeight::SEMIBOLD),
            "bold" => Ok(FontWeight::BOLD),
            "extrabold" | "extra_bold" => Ok(FontWeight::EXTRA_BOLD),
            "black" => Ok(FontWeight::BLACK),
            other => bail!("invalid font_weight {other:?} for syntax.{field}"),
        };
    }
    bail!("syntax.{field}.font_weight must be a number (100..=900) or weight name");
}

fn parse_syntax_style_value(val: &Value, scope: &str) -> Result<SyntaxStyleOverride> {
    if let Some(s) = val.as_str() {
        let rgba = Rgba::from_hex(s).with_context(|| format!("invalid color for syntax.{scope}: {s:?}"))?;
        return Ok(SyntaxStyleOverride::from_color(rgba.into()));
    }
    let Some(obj) = val.as_object() else {
        bail!("syntax.{scope} must be a hex color string or style object");
    };
    let color = match obj.get("color") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_hex(v, &format!("{scope}.color"))?),
    };
    let background_color = match obj.get("background_color") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_hex(v, &format!("{scope}.background_color"))?),
    };
    let font_style = match obj.get("font_style") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_font_style(v, scope)?),
    };
    let font_weight = match obj.get("font_weight") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_font_weight(v, scope)?),
    };
    let underline = match obj.get("underline") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(Value::Bool(true)) => Some(UnderlineStyle { color, wavy: false }),
        Some(Value::Object(ul)) => {
            let ul_color = match ul.get("color") {
                None | Some(Value::Null) => color,
                Some(v) => Some(parse_hex(v, &format!("{scope}.underline.color"))?),
            };
            let wavy = ul.get("wavy").and_then(Value::as_bool).unwrap_or(false);
            Some(UnderlineStyle { color: ul_color, wavy })
        }
        Some(_) => bail!("syntax.{scope}.underline must be a boolean or object"),
    };
    let strikethrough = match obj.get("strikethrough") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => bail!("syntax.{scope}.strikethrough must be a boolean"),
    };
    let fade_out = match obj.get("fade_out") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let Some(n) = v.as_f64().filter(|n| n.is_finite()) else {
                bail!("syntax.{scope}.fade_out must be a finite number");
            };
            Some((n as f32).clamp(0.0, 1.0))
        }
    };
    Ok(SyntaxStyleOverride { color, background_color, font_weight, font_style, underline, strikethrough, fade_out })
}

/// Serialize a [`HighlightStyle`] to clean JSON (hex string when color-only,
/// or style object when font style/weight/decorations/background are set).
pub fn highlight_style_to_json(style: HighlightStyle) -> Value {
    let has_extras = style.background_color.is_some()
        || style.font_style.is_some()
        || style.font_weight.is_some()
        || style.underline.is_some()
        || style.strikethrough
        || style.fade_out.is_some();

    if !has_extras && let Some(c) = style.color {
        return Value::String(c.to_rgba().to_hex());
    }

    let mut obj = Map::new();
    if let Some(c) = style.color {
        obj.insert("color".to_owned(), Value::String(c.to_rgba().to_hex()));
    }
    if let Some(bg) = style.background_color {
        obj.insert("background_color".to_owned(), Value::String(bg.to_rgba().to_hex()));
    }
    if let Some(fs) = style.font_style {
        let s = match fs {
            FontStyle::Normal => "normal",
            FontStyle::Italic => "italic",
            FontStyle::Oblique => "oblique",
        };
        obj.insert("font_style".to_owned(), Value::String(s.to_owned()));
    }
    if let Some(fw) = style.font_weight {
        obj.insert("font_weight".to_owned(), Value::from(fw.0.round() as u32));
    }
    if let Some(ul) = style.underline {
        if ul.wavy || ul.color.is_some() && ul.color != style.color {
            let mut ul_obj = Map::new();
            if let Some(c) = ul.color {
                ul_obj.insert("color".to_owned(), Value::String(c.to_rgba().to_hex()));
            }
            if ul.wavy {
                ul_obj.insert("wavy".to_owned(), Value::Bool(true));
            }
            obj.insert("underline".to_owned(), Value::Object(ul_obj));
        } else {
            obj.insert("underline".to_owned(), Value::Bool(true));
        }
    }
    if style.strikethrough {
        obj.insert("strikethrough".to_owned(), Value::Bool(true));
    }
    if let Some(fade) = style.fade_out {
        obj.insert("fade_out".to_owned(), Value::from(fade));
    }
    Value::Object(obj)
}
