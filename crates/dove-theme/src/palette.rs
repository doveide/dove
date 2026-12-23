//! Pure GPUI-free color palettes, design metrics, appearance preferences, and
//! derived preview / accent helpers.

use dove_types::{Hsla, Rgba};

use crate::{
    impl_refineable_struct,
    refine::Refineable,
    types::{Appearance, ThemeKey, ThemeSource},
};

/// Default bundled UI font family.
pub const UI_FONT: &str = "Inter";
/// Default bundled monospace font family.
pub const MONO_FONT: &str = "JetBrains Mono";

/// Syntax colors for the code editor and markdown code blocks.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntaxPalette {
    pub keyword: Hsla,
    pub number: Hsla,
    pub string: Hsla,
    pub comment: Hsla,
    pub type_: Hsla,
    pub function: Hsla,
    pub constant: Hsla,
    pub punctuation: Hsla,
    pub tag: Hsla,
    pub attribute: Hsla,
    pub title: Hsla,
}

impl_refineable_struct! {
    pub struct SyntaxPaletteOverride for SyntaxPalette {
        pub keyword: Hsla,
        pub number: Hsla,
        pub string: Hsla,
        pub comment: Hsla,
        pub type_: Hsla,
        pub function: Hsla,
        pub constant: Hsla,
        pub punctuation: Hsla,
        pub tag: Hsla,
        pub attribute: Hsla,
        pub title: Hsla,
    }
}

/// Profiler flame graph colors.
#[derive(Clone, Debug, PartialEq)]
pub struct FlamePalette {
    pub system: Hsla,
    pub hot: Hsla,
    pub palette: [Hsla; 5],
    pub text: Hsla,
}

impl_refineable_struct! {
    pub struct FlamePaletteOverride for FlamePalette {
        pub system: Hsla,
        pub hot: Hsla,
        pub palette: [Hsla; 5],
        pub text: Hsla,
    }
}

/// Flock flow node editor and live view colors.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowPalette {
    pub canvas_bg: Hsla,
    pub chrome_bg: Hsla,
    pub grid_minor: Hsla,
    pub grid_major: Hsla,
    pub node_bg: Hsla,
    pub node_bg_selected: Hsla,
    pub node_border: Hsla,
    pub node_shadow: Hsla,
    pub chip_bg: Hsla,
    pub tool_chip_bg: Hsla,
    pub head_agent: Hsla,
    pub head_control: Hsla,
    pub head_tool: Hsla,
    pub head_trigger: Hsla,
    pub head_output: Hsla,
    pub icon_control: Hsla,
    pub icon_tool: Hsla,
    pub icon_trigger: Hsla,
    pub icon_output: Hsla,
    pub exec: Hsla,
    pub delegate: Hsla,
    pub data: Hsla,
    pub talk: Hsla,
    pub pin_text: Hsla,
    pub pin_files: Hsla,
    pub pin_yesno: Hsla,
    pub pin_list: Hsla,
    pub ask: Hsla,
    pub wire_yes: Hsla,
    pub wire_no: Hsla,
    pub ai: Hsla,
    pub grey: Hsla,
    pub port_fill: Hsla,
    pub selection: Hsla,
    pub marquee_fill: Hsla,
    pub pill_bg: Hsla,
    pub pill_border: Hsla,
    pub legend_bg: Hsla,
    pub legend_border: Hsla,
    pub badge_bg: Hsla,
    pub running: Hsla,
    pub done: Hsla,
    pub failed: Hsla,
    pub queued: Hsla,
}

impl_refineable_struct! {
    pub struct FlowPaletteOverride for FlowPalette {
        pub canvas_bg: Hsla,
        pub chrome_bg: Hsla,
        pub grid_minor: Hsla,
        pub grid_major: Hsla,
        pub node_bg: Hsla,
        pub node_bg_selected: Hsla,
        pub node_border: Hsla,
        pub node_shadow: Hsla,
        pub chip_bg: Hsla,
        pub tool_chip_bg: Hsla,
        pub head_agent: Hsla,
        pub head_control: Hsla,
        pub head_tool: Hsla,
        pub head_trigger: Hsla,
        pub head_output: Hsla,
        pub icon_control: Hsla,
        pub icon_tool: Hsla,
        pub icon_trigger: Hsla,
        pub icon_output: Hsla,
        pub exec: Hsla,
        pub delegate: Hsla,
        pub data: Hsla,
        pub talk: Hsla,
        pub pin_text: Hsla,
        pub pin_files: Hsla,
        pub pin_yesno: Hsla,
        pub pin_list: Hsla,
        pub ask: Hsla,
        pub wire_yes: Hsla,
        pub wire_no: Hsla,
        pub ai: Hsla,
        pub grey: Hsla,
        pub port_fill: Hsla,
        pub selection: Hsla,
        pub marquee_fill: Hsla,
        pub pill_bg: Hsla,
        pub pill_border: Hsla,
        pub legend_bg: Hsla,
        pub legend_border: Hsla,
        pub badge_bg: Hsla,
        pub running: Hsla,
        pub done: Hsla,
        pub failed: Hsla,
        pub queued: Hsla,
    }
}

/// Brand colors for file-type icons.
#[derive(Clone, Debug, PartialEq)]
pub struct FileTypePalette {
    pub rust: Hsla,
    pub toml: Hsla,
    pub markdown: Hsla,
    pub git: Hsla,
    pub c: Hsla,
    pub cpp: Hsla,
    pub go: Hsla,
    pub cmake: Hsla,
    pub python: Hsla,
    pub typescript: Hsla,
    pub zig: Hsla,
}

impl_refineable_struct! {
    pub struct FileTypePaletteOverride for FileTypePalette {
        pub rust: Hsla,
        pub toml: Hsla,
        pub markdown: Hsla,
        pub git: Hsla,
        pub c: Hsla,
        pub cpp: Hsla,
        pub go: Hsla,
        pub cmake: Hsla,
        pub python: Hsla,
        pub typescript: Hsla,
        pub zig: Hsla,
    }
}

/// Complete semantic color palette for a theme, 100% renderer-agnostic.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemePalette {
    // Surfaces & borders
    pub window_bg: Hsla,
    pub chrome_bg: Hsla,
    pub panel_bg: Hsla,
    pub raised_bg: Hsla,
    pub hover_bg: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub hairline: Hsla,
    pub input_bg: Hsla,
    pub tooltip_bg: Hsla,
    pub popover_bg: Hsla,
    pub sheet_bg: Hsla,
    pub card_bg: Hsla,
    pub well_bg: Hsla,
    pub pill_bg: Hsla,
    pub shadow: Hsla,
    pub scrim: Hsla,
    pub agent_stack_bg: Hsla,
    pub agent_stack_ring: Hsla,
    pub warning_surface: Hsla,
    pub error_surface: Hsla,
    pub veil_base: Hsla,

    // Text / ink
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub text_faint: Hsla,
    pub line_number: Hsla,
    pub code_text: Hsla,
    pub removed_text: Hsla,
    pub removed_code: Hsla,
    pub added_ink: Hsla,
    pub step_done: Hsla,
    pub error_text: Hsla,
    pub struck_text: Hsla,
    pub flag_ink: Hsla,

    // Accents & status
    pub accent: Hsla,
    pub accent_tint: Hsla,
    pub accent_border: Hsla,
    pub link: Hsla,
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,
    pub status_done: Hsla,

    // 9 semantic hues
    pub red: Hsla,
    pub yellow: Hsla,
    pub green: Hsla,
    pub blue: Hsla,
    pub pink: Hsla,
    pub teal: Hsla,
    pub indigo: Hsla,
    pub purple: Hsla,
    pub orange: Hsla,

    // Git
    pub git_added: Hsla,
    pub git_modified: Hsla,
    pub git_deleted: Hsla,
    pub git_conflict: Hsla,

    // Brand marks & avatars
    pub mark_bg: Hsla,
    pub flock_tile: Hsla,
    pub flock_mark: Hsla,
    pub avatars: [Hsla; 8],

    // Sub-palettes
    pub filetype: FileTypePalette,
    pub syntax: SyntaxPalette,
    pub flame: FlamePalette,
    pub flow: FlowPalette,

    // Terminal
    pub terminal_ansi: [Hsla; 16],
    pub terminal_selection: Hsla,
}

/// Partial color overrides applied via [`Refineable`] on [`ThemePalette`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThemePaletteOverride {
    pub window_bg: Option<Hsla>,
    pub chrome_bg: Option<Hsla>,
    pub panel_bg: Option<Hsla>,
    pub raised_bg: Option<Hsla>,
    pub hover_bg: Option<Hsla>,
    pub border: Option<Hsla>,
    pub border_strong: Option<Hsla>,
    pub hairline: Option<Hsla>,
    pub input_bg: Option<Hsla>,
    pub tooltip_bg: Option<Hsla>,
    pub popover_bg: Option<Hsla>,
    pub sheet_bg: Option<Hsla>,
    pub card_bg: Option<Hsla>,
    pub well_bg: Option<Hsla>,
    pub pill_bg: Option<Hsla>,
    pub shadow: Option<Hsla>,
    pub scrim: Option<Hsla>,
    pub agent_stack_bg: Option<Hsla>,
    pub agent_stack_ring: Option<Hsla>,
    pub warning_surface: Option<Hsla>,
    pub error_surface: Option<Hsla>,
    pub veil_base: Option<Hsla>,

    pub text: Option<Hsla>,
    pub text_secondary: Option<Hsla>,
    pub text_muted: Option<Hsla>,
    pub text_faint: Option<Hsla>,
    pub line_number: Option<Hsla>,
    pub code_text: Option<Hsla>,
    pub removed_text: Option<Hsla>,
    pub removed_code: Option<Hsla>,
    pub added_ink: Option<Hsla>,
    pub step_done: Option<Hsla>,
    pub error_text: Option<Hsla>,
    pub struck_text: Option<Hsla>,
    pub flag_ink: Option<Hsla>,

    pub accent: Option<Hsla>,
    pub accent_tint: Option<Hsla>,
    pub accent_border: Option<Hsla>,
    pub link: Option<Hsla>,
    pub primary: Option<Hsla>,
    pub on_primary: Option<Hsla>,
    pub danger: Option<Hsla>,
    pub warning: Option<Hsla>,
    pub status_done: Option<Hsla>,

    pub red: Option<Hsla>,
    pub yellow: Option<Hsla>,
    pub green: Option<Hsla>,
    pub blue: Option<Hsla>,
    pub pink: Option<Hsla>,
    pub teal: Option<Hsla>,
    pub indigo: Option<Hsla>,
    pub purple: Option<Hsla>,
    pub orange: Option<Hsla>,

    pub git_added: Option<Hsla>,
    pub git_modified: Option<Hsla>,
    pub git_deleted: Option<Hsla>,
    pub git_conflict: Option<Hsla>,

    pub mark_bg: Option<Hsla>,
    pub flock_tile: Option<Hsla>,
    pub flock_mark: Option<Hsla>,
    pub avatars: Option<[Hsla; 8]>,

    pub filetype: Option<FileTypePaletteOverride>,
    pub syntax: Option<SyntaxPaletteOverride>,
    pub flame: Option<FlamePaletteOverride>,
    pub flow: Option<FlowPaletteOverride>,

    pub terminal_ansi: Option<[Hsla; 16]>,
    pub terminal_selection: Option<Hsla>,
}

impl ThemePaletteOverride {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Refineable for ThemePalette {
    type Refinement = ThemePaletteOverride;

    fn refine(&mut self, r: &Self::Refinement) {
        macro_rules! apply {
            ($($field:ident),+ $(,)?) => {
                $(if let Some(v) = r.$field { self.$field = v; })+
            };
        }
        apply!(
            window_bg,
            chrome_bg,
            panel_bg,
            raised_bg,
            hover_bg,
            border,
            border_strong,
            hairline,
            input_bg,
            tooltip_bg,
            popover_bg,
            sheet_bg,
            card_bg,
            well_bg,
            pill_bg,
            shadow,
            scrim,
            agent_stack_bg,
            agent_stack_ring,
            warning_surface,
            error_surface,
            veil_base,
            text,
            text_secondary,
            text_muted,
            text_faint,
            line_number,
            code_text,
            removed_text,
            removed_code,
            added_ink,
            step_done,
            error_text,
            struck_text,
            flag_ink,
            accent,
            accent_tint,
            accent_border,
            link,
            primary,
            on_primary,
            danger,
            warning,
            status_done,
            red,
            yellow,
            green,
            blue,
            pink,
            teal,
            indigo,
            purple,
            orange,
            git_added,
            git_modified,
            git_deleted,
            git_conflict,
            mark_bg,
            flock_tile,
            flock_mark,
            avatars,
            terminal_ansi,
            terminal_selection,
        );

        // Coherent cascades when a minimal theme sets core tokens without
        // explicitly overriding tightly-coupled derived tokens.
        if r.window_bg.is_none()
            && let Some(c) = r.chrome_bg
        {
            self.window_bg = c;
        }
        if r.popover_bg.is_none()
            && let Some(c) = r.raised_bg
        {
            self.popover_bg = c;
        }
        if r.sheet_bg.is_none()
            && let Some(c) = r.panel_bg
        {
            self.sheet_bg = c;
        }
        if r.agent_stack_ring.is_none()
            && let Some(c) = r.chrome_bg
        {
            self.agent_stack_ring = c;
        }
        if r.primary.is_none()
            && let Some(c) = r.text
        {
            self.primary = c;
        }
        if r.code_text.is_none()
            && let Some(c) = r.text
        {
            self.code_text = c;
        }
        if r.accent_tint.is_none()
            && let Some(c) = r.accent
        {
            self.accent_tint = with_alpha(c, 0x24);
        }
        if r.accent_border.is_none()
            && let Some(c) = r.accent
        {
            self.accent_border = with_alpha(c, 0x80);
        }
        if r.link.is_none()
            && let Some(c) = r.accent
        {
            self.link = c;
        }
        if r.danger.is_none()
            && let Some(c) = r.red
        {
            self.danger = c;
        }
        if r.warning.is_none()
            && let Some(c) = r.yellow
        {
            self.warning = c;
        }
        if r.status_done.is_none()
            && let Some(c) = r.green
        {
            self.status_done = c;
        }
        if r.terminal_selection.is_none()
            && let Some(c) = r.accent
        {
            self.terminal_selection = with_alpha(c, 0x48);
        }

        // Sub-palettes: cascade panel_bg / chrome_bg to flow when unset, then apply explicit overrides.
        if let Some(c) = r.panel_bg
            && r.flow.as_ref().and_then(|f| f.canvas_bg).is_none()
        {
            self.flow.canvas_bg = c;
        }
        if let Some(c) = r.chrome_bg
            && r.flow.as_ref().and_then(|f| f.chrome_bg).is_none()
        {
            self.flow.chrome_bg = c;
        }
        if let Some(ft) = &r.filetype {
            self.filetype.refine(ft);
        }
        if let Some(syn) = &r.syntax {
            self.syntax.refine(syn);
        }
        if let Some(fl) = &r.flame {
            self.flame.refine(fl);
        }
        if let Some(flow) = &r.flow {
            self.flow.refine(flow);
        }
    }
}

/// Automatically derived miniature window preview colors for theme cards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemePreviewData {
    pub side: Hsla,
    pub code: Hsla,
    pub side_line: Hsla,
    pub code_line: Hsla,
    pub accent: Hsla,
    pub keyword: Hsla,
    pub function: Hsla,
}

impl ThemePalette {
    /// Derive miniature preview card colors directly from the semantic palette tokens.
    pub fn preview(&self) -> ThemePreviewData {
        let side_line = self.text_muted.to_rgba().mix_oklab(self.chrome_bg.to_rgba(), 0.45).into();
        ThemePreviewData {
            side: self.chrome_bg,
            code: self.panel_bg,
            side_line,
            code_line: self.text_faint,
            accent: self.accent,
            keyword: self.syntax.keyword,
            function: self.syntax.function,
        }
    }

    /// Translucent overlay tinted with `veil_base` (white on dark, black on light).
    pub fn veil(&self, appearance: Appearance, alpha: u8) -> Hsla {
        with_alpha(self.veil_base, if appearance.is_dark() { alpha } else { light_veil(alpha) })
    }

    /// Sunken black fill at `alpha` (scaled to 20% on light themes).
    pub fn shade(&self, appearance: Appearance, alpha: u8) -> Hsla {
        with_alpha(hsla_hex(0x000000), if appearance.is_dark() { alpha } else { scale_alpha(alpha, 0.2) })
    }
}

/// Spacing, radii, dock sizes, and typography metrics (100% GPUI-free).
#[derive(Clone, Debug, PartialEq)]
pub struct DesignMetrics {
    pub radius_pane: f32,
    pub radius_control: f32,
    pub radius_sheet: f32,
    pub radius_bar: f32,
    pub radius_popover: f32,
    pub pane_gap: f32,
    pub top_strip_height: f32,
    pub dock_bar_height: f32,
    pub dock_bar_width: f32,
    pub dock_bar_bottom: f32,
    pub nest_card_border: f32,
    pub nest_card_width: f32,
    pub nest_card_height: f32,
    pub hint_bar_height: f32,
    pub left_dock_width: f32,
    pub right_dock_width: f32,
    pub bottom_dock_height: f32,
    pub left_dock_min_width: f32,
    pub right_dock_min_width: f32,
    pub bottom_dock_min_height: f32,

    pub ui_font: String,
    pub mono_font: String,
    pub ui_size: f32,
    pub mono_size: f32,
    pub row_size: f32,
    pub status_size: f32,
    pub editor_line_height: f32,
    pub line_number_size: f32,
    pub chip_size: f32,
    pub terminal_line_height: f32,
    pub compact: bool,
}

impl Default for DesignMetrics {
    fn default() -> Self {
        Self {
            radius_pane: 10.0,
            radius_control: 6.0,
            radius_sheet: 12.0,
            radius_bar: 9.0,
            radius_popover: 10.0,
            pane_gap: 1.0,
            top_strip_height: 44.0,
            dock_bar_height: 56.0,
            dock_bar_width: 840.0,
            dock_bar_bottom: 18.0,
            nest_card_border: 2.0,
            nest_card_width: 310.0,
            nest_card_height: 296.0,
            hint_bar_height: 44.0,
            left_dock_width: 264.0,
            right_dock_width: 344.0,
            bottom_dock_height: 270.0,
            left_dock_min_width: 200.0,
            right_dock_min_width: 280.0,
            bottom_dock_min_height: 160.0,
            ui_font: UI_FONT.to_owned(),
            mono_font: MONO_FONT.to_owned(),
            ui_size: 13.0,
            mono_size: 12.5,
            row_size: 12.5,
            status_size: 11.5,
            editor_line_height: 20.0,
            line_number_size: 11.5,
            chip_size: 11.0,
            terminal_line_height: 1.6,
            compact: false,
        }
    }
}

impl DesignMetrics {
    pub fn tree_row(&self) -> f32 {
        if self.compact { 20.0 } else { 24.0 }
    }

    pub fn editor_bar(&self) -> f32 {
        if self.compact { 32.0 } else { 38.0 }
    }

    pub fn panel_bar(&self) -> f32 {
        if self.compact { 30.0 } else { 36.0 }
    }
}

impl_refineable_struct! {
    pub struct DesignMetricsOverride for DesignMetrics {
        pub radius_pane: f32,
        pub radius_control: f32,
        pub radius_sheet: f32,
        pub radius_bar: f32,
        pub radius_popover: f32,
        pub pane_gap: f32,
        pub ui_font: String,
        pub mono_font: String,
        pub ui_size: f32,
        pub mono_size: f32,
        pub row_size: f32,
        pub status_size: f32,
        pub editor_line_height: f32,
        pub line_number_size: f32,
        pub chip_size: f32,
        pub terminal_line_height: f32,
        pub compact: bool,
    }
}

/// Non-color visual presentation toggles controlled in Settings › Appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppearancePrefs {
    pub code_ligatures: bool,
    pub file_icons: bool,
    pub agent_labels: bool,
}

impl Default for AppearancePrefs {
    fn default() -> Self {
        Self { code_ligatures: true, file_icons: true, agent_labels: true }
    }
}

/// A complete loaded theme specification.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeSpec {
    pub key: ThemeKey,
    pub name: String,
    pub author: Option<String>,
    pub description: Option<String>,
    pub source: ThemeSource,
    pub palette: ThemePalette,
    pub metrics: DesignMetrics,
}

/// Partial override applied to a [`ThemeSpec`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThemeSpecOverride {
    pub palette: Option<ThemePaletteOverride>,
    pub metrics: Option<DesignMetricsOverride>,
}

impl ThemeSpecOverride {
    pub fn is_empty(&self) -> bool {
        self.palette.as_ref().is_none_or(ThemePaletteOverride::is_empty)
            && self.metrics.as_ref().is_none_or(DesignMetricsOverride::is_empty)
    }
}

impl Refineable for ThemeSpec {
    type Refinement = ThemeSpecOverride;

    fn refine(&mut self, refinement: &Self::Refinement) {
        if let Some(palette) = &refinement.palette {
            self.palette.refine(palette);
        }
        if let Some(metrics) = &refinement.metrics {
            self.metrics.refine(metrics);
        }
    }
}

/// Accent swatch choices offered in Settings › Appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accent {
    Blue,
    Purple,
    Pink,
    Yellow,
    Green,
    Graphite,
}

impl Accent {
    pub const ALL: [Accent; 6] = [Accent::Blue, Accent::Purple, Accent::Pink, Accent::Yellow, Accent::Green, Accent::Graphite];

    pub const fn id(self) -> &'static str {
        match self {
            Accent::Blue => "blue",
            Accent::Purple => "purple",
            Accent::Pink => "pink",
            Accent::Yellow => "yellow",
            Accent::Green => "green",
            Accent::Graphite => "graphite",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Accent::Blue => "Blue",
            Accent::Purple => "Purple",
            Accent::Pink => "Pink",
            Accent::Yellow => "Yellow",
            Accent::Green => "Green",
            Accent::Graphite => "Graphite",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|accent| accent.id() == id).unwrap_or(Accent::Blue)
    }

    pub fn color(self, appearance: Appearance) -> Hsla {
        hsla_hex(match (self, appearance.is_dark()) {
            (Accent::Blue, true) => 0x409cff,
            (Accent::Blue, false) => 0x0a6cdb,
            (Accent::Purple, true) => 0xbf5af2,
            (Accent::Purple, false) => 0x8e3cc4,
            (Accent::Pink, true) => 0xff6482,
            (Accent::Pink, false) => 0xd42a55,
            (Accent::Yellow, true) => 0xffd60a,
            (Accent::Yellow, false) => 0xa05a00,
            (Accent::Green, true) => 0x30d158,
            (Accent::Green, false) => 0x1e8e3e,
            (Accent::Graphite, true) => 0x8e8e93,
            (Accent::Graphite, false) => 0x6e6e73,
        })
    }

    pub fn swatch(self, appearance: Appearance) -> Hsla {
        match (self, appearance.is_dark()) {
            (Accent::Graphite, false) => hsla_hex(0xaeaeb2),
            _ => vivid(self.color(appearance)),
        }
    }
}

/// The light theme's deepened ink hues paired with their vivid tint hues.
const LIGHT_INKS: [(u32, u32); 12] = [
    (0xd70015, 0xff453a),
    (0xa05a00, 0xffd60a),
    (0x1e8e3e, 0x30d158),
    (0x0a6cdb, 0x409cff),
    (0xd42a55, 0xff6482),
    (0x0f8c88, 0x63e6e2),
    (0x5856d6, 0x7d7aff),
    (0x8e3cc4, 0xbf5af2),
    (0xc46a00, 0xff9f0a),
    (0x0a84c6, 0x64d2ff),
    (0x4c8c0e, 0xa8db5a),
    (0x6e56cf, 0xb4a1ff),
];

/// Map a light theme's deepened ink hue back to its vivid tint hue; other
/// colors pass through unchanged.
pub fn vivid(color: Hsla) -> Hsla {
    if color.s == 0.0 {
        return color;
    }
    let rgba = color.to_rgba();
    let channel = |v: f32| u32::from((v.clamp(0.0, 1.0) * 255.0).round() as u8);
    let value = (channel(rgba.r) << 16) | (channel(rgba.g) << 8) | channel(rgba.b);
    match LIGHT_INKS.iter().find(|(ink, _)| *ink == value) {
        Some((_, bright)) => Hsla { a: color.a, ..hsla_hex(*bright) },
        None => color,
    }
}

/// Apply an alpha byte `0..=255` to `color`, promoting deepened light inks to
/// their vivid counterpart first.
pub fn with_alpha(color: Hsla, alpha: u8) -> Hsla {
    Hsla { a: f32::from(alpha) / 255.0, ..vivid(color) }
}

/// Construct an opaque [`Hsla`] from `0xRRGGBB`.
pub fn hsla_hex(rgb: u32) -> Hsla {
    Rgba::from_u32((rgb << 8) | 0xff).into()
}

/// Construct an [`Hsla`] from `0xRRGGBBAA`.
pub fn hsla_hexa(rgba: u32) -> Hsla {
    Rgba::from_u32(rgba).into()
}

pub fn scale_alpha(alpha: u8, factor: f32) -> u8 {
    (f32::from(alpha) * factor).round() as u8
}

pub fn light_veil(alpha: u8) -> u8 {
    scale_alpha(alpha, if alpha < 0x0f { 0.7 } else { 0.8 })
}
