//! Pure GPUI-free color palettes, OKLab/OKLCH perceptual token derivation,
//! design metrics, appearance preferences, and derived preview / accent helpers.

use dove_types::{Hsla, Oklab, Oklch, Rgba};

use crate::{
    impl_refineable_struct,
    refine::Refineable,
    syntax::{SyntaxTheme, SyntaxThemeOverride},
    types::{Appearance, ThemeKey, ThemeSource},
};

/// Default bundled UI font family.
pub const UI_FONT: &str = "Inter";
/// Default bundled monospace font family.
pub const MONO_FONT: &str = "JetBrains Mono";

/// Hue-steered OKLCH agent role colors guaranteed legible against the active
/// panel background and visually separated from the theme accent.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRoleColors {
    pub worker: Hsla,
    pub reviewer: Hsla,
    pub tester: Hsla,
    pub lead: Hsla,
    pub ai: Hsla,
}

impl_refineable_struct! {
    pub struct AgentRoleColorsOverride for AgentRoleColors {
        pub worker: Hsla,
        pub reviewer: Hsla,
        pub tester: Hsla,
        pub lead: Hsla,
        pub ai: Hsla,
    }
}

/// Core syntax colors for the code editor, previews, and markdown code blocks.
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
    pub surface_subtle: Hsla,
    pub surface_hover: Hsla,
    pub surface_active: Hsla,
    pub surface_selected: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub border_default: Hsla,
    pub border_strong: Hsla,
    pub hairline: Hsla,
    pub input_bg: Hsla,
    pub tooltip_bg: Hsla,
    pub tooltip_text: Hsla,
    pub tooltip_border: Hsla,
    pub popover_bg: Hsla,
    pub sheet_bg: Hsla,
    pub card_bg: Hsla,
    pub well_bg: Hsla,
    pub pill_bg: Hsla,
    pub shadow: Hsla,
    pub scrim: Hsla,
    pub toggle_knob: Hsla,
    pub agent_stack_bg: Hsla,
    pub agent_stack_ring: Hsla,
    pub warning_surface: Hsla,
    pub error_surface: Hsla,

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

    // Accents & WCAG-safe foregrounds
    pub accent: Hsla,
    pub accent_tint: Hsla,
    pub accent_border: Hsla,
    pub on_accent: Hsla,
    pub link: Hsla,
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub danger: Hsla,
    pub on_danger: Hsla,
    pub warning: Hsla,
    pub on_warning: Hsla,
    pub status_done: Hsla,
    pub on_success: Hsla,

    // 9 literal semantic hues (decoupled from `accent`)
    pub red: Hsla,
    pub yellow: Hsla,
    pub green: Hsla,
    pub blue: Hsla,
    pub pink: Hsla,
    pub teal: Hsla,
    pub indigo: Hsla,
    pub purple: Hsla,
    pub orange: Hsla,

    // Hue-steered agent role colors
    pub agent_roles: AgentRoleColors,

    // Git
    pub git_added: Hsla,
    pub git_modified: Hsla,
    pub git_deleted: Hsla,
    pub git_conflict: Hsla,

    // Brand marks & avatars
    pub mark_bg: Hsla,
    pub brand_tile_bg: Hsla,
    pub brand_mark_dark: [Hsla; 3],
    pub brand_mark_light: [Hsla; 3],
    pub flock_tile: Hsla,
    pub flock_mark: Hsla,
    pub avatars: [Hsla; 8],

    // Sub-palettes
    pub filetype: FileTypePalette,
    pub syntax: SyntaxPalette,
    pub syntax_theme: SyntaxTheme,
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
    pub surface_subtle: Option<Hsla>,
    pub surface_hover: Option<Hsla>,
    pub surface_active: Option<Hsla>,
    pub surface_selected: Option<Hsla>,
    pub border: Option<Hsla>,
    pub border_subtle: Option<Hsla>,
    pub border_default: Option<Hsla>,
    pub border_strong: Option<Hsla>,
    pub hairline: Option<Hsla>,
    pub input_bg: Option<Hsla>,
    pub tooltip_bg: Option<Hsla>,
    pub tooltip_text: Option<Hsla>,
    pub tooltip_border: Option<Hsla>,
    pub popover_bg: Option<Hsla>,
    pub sheet_bg: Option<Hsla>,
    pub card_bg: Option<Hsla>,
    pub well_bg: Option<Hsla>,
    pub pill_bg: Option<Hsla>,
    pub shadow: Option<Hsla>,
    pub scrim: Option<Hsla>,
    pub toggle_knob: Option<Hsla>,
    pub agent_stack_bg: Option<Hsla>,
    pub agent_stack_ring: Option<Hsla>,
    pub warning_surface: Option<Hsla>,
    pub error_surface: Option<Hsla>,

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
    pub on_accent: Option<Hsla>,
    pub link: Option<Hsla>,
    pub primary: Option<Hsla>,
    pub on_primary: Option<Hsla>,
    pub danger: Option<Hsla>,
    pub on_danger: Option<Hsla>,
    pub warning: Option<Hsla>,
    pub on_warning: Option<Hsla>,
    pub status_done: Option<Hsla>,
    pub on_success: Option<Hsla>,

    pub red: Option<Hsla>,
    pub yellow: Option<Hsla>,
    pub green: Option<Hsla>,
    pub blue: Option<Hsla>,
    pub pink: Option<Hsla>,
    pub teal: Option<Hsla>,
    pub indigo: Option<Hsla>,
    pub purple: Option<Hsla>,
    pub orange: Option<Hsla>,

    pub agent_roles: Option<AgentRoleColorsOverride>,

    pub git_added: Option<Hsla>,
    pub git_modified: Option<Hsla>,
    pub git_deleted: Option<Hsla>,
    pub git_conflict: Option<Hsla>,

    pub mark_bg: Option<Hsla>,
    pub brand_tile_bg: Option<Hsla>,
    pub brand_mark_dark: Option<[Hsla; 3]>,
    pub brand_mark_light: Option<[Hsla; 3]>,
    pub flock_tile: Option<Hsla>,
    pub flock_mark: Option<Hsla>,
    pub avatars: Option<[Hsla; 8]>,

    pub filetype: Option<FileTypePaletteOverride>,
    pub syntax: Option<SyntaxPaletteOverride>,
    pub syntax_theme: Option<SyntaxThemeOverride>,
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
            surface_subtle,
            surface_hover,
            surface_active,
            surface_selected,
            border,
            border_subtle,
            border_default,
            border_strong,
            hairline,
            input_bg,
            tooltip_bg,
            tooltip_text,
            tooltip_border,
            popover_bg,
            sheet_bg,
            card_bg,
            well_bg,
            pill_bg,
            shadow,
            scrim,
            toggle_knob,
            agent_stack_bg,
            agent_stack_ring,
            warning_surface,
            error_surface,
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
            on_accent,
            link,
            primary,
            on_primary,
            danger,
            on_danger,
            warning,
            on_warning,
            status_done,
            on_success,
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
            brand_tile_bg,
            brand_mark_dark,
            brand_mark_light,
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
        // Rebuild derived SyntaxTheme scopes whenever core palette or syntax tokens changed,
        // then layer any explicit rich `syntax_theme` overrides on top.
        let core_syntax_changed = r.syntax.is_some() || r.panel_bg.is_some() || r.text.is_some() || r.link.is_some() || r.accent.is_some();
        if core_syntax_changed {
            let mut rebuilt =
                SyntaxTheme::from_palette_colors(&self.syntax, self.panel_bg, self.text, self.text_muted, self.link, self.accent);
            // Preserve any custom scopes previously loaded on `self.syntax_theme` that aren't in the defaults.
            for (scope, style) in self.syntax_theme.iter() {
                if !rebuilt.captures.contains_key(scope) {
                    rebuilt.insert(scope.to_owned(), style);
                }
            }
            self.syntax_theme = rebuilt;
        }
        if let Some(st) = &r.syntax_theme {
            self.syntax_theme.refine(st);
            // Mirror core 11 scopes back onto `self.syntax` so preview cards stay in sync.
            self.sync_syntax_palette_from_theme();
        }
        if let Some(fl) = &r.flame {
            self.flame.refine(fl);
        }
        if let Some(flow) = &r.flow {
            self.flow.refine(flow);
        }

        // Auto-derive OKLab semantic state tokens, WCAG foregrounds, tooltip contrast,
        // and hue-steered agent roles only when their upstream inputs changed in `r`,
        // preserving any explicit custom values on the base palette.
        self.derive_semantic_tokens_for_refinement(r);

        if let Some(roles) = &r.agent_roles {
            self.agent_roles.refine(roles);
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

    /// Perceptually uniform OKLab surface-blended overlay step (`strength` in `0.0..=1.0`).
    ///
    /// Tints toward the active theme's ink (never raw `#ffffff`/`#000000`) with a
    /// continuous perceptual opacity curve that adapts to dark, light, tinted,
    /// and high-contrast themes.
    pub fn surface_step(&self, strength: f32) -> Hsla {
        let s = strength.clamp(0.0, 1.0);
        if s <= 1e-4 {
            return Hsla::new(0.0, 0.0, 0.0, 0.0);
        }
        let bg = self.panel_bg.to_rgba();
        let fg = self.text.to_rgba();
        let bg_l = Oklab::from(bg).l.clamp(0.0, 1.0);
        // Harmonize overlay ink with the theme's own foreground in OKLab.
        let ink = bg.mix_oklab(fg, 0.92).with_alpha(1.0);
        // Continuous perceptual opacity curve: gentle on bright light surfaces,
        // crisp on dark and high-contrast surfaces.
        let alpha = s.powf(1.0 + 0.12 * bg_l).clamp(0.0, 1.0);
        Hsla::from(ink.with_alpha(alpha))
    }

    /// Sunken black shade at `alpha` (scaled gently on light themes based on OKLab lightness).
    pub fn shade(&self, appearance: Appearance, alpha: u8) -> Hsla {
        let factor = if appearance.is_dark() { 1.0 } else { 0.2 };
        Hsla { a: f32::from(scale_alpha(alpha, factor)) / 255.0, ..hsla_hex(0x000000) }
    }

    /// Auto-derive semantic state tokens, WCAG-safe foregrounds, tooltip contrast,
    /// and hue-steered agent roles via OKLab for every token not explicitly set in
    /// `explicit`.
    pub fn derive_semantic_tokens(&mut self, explicit: Option<&ThemePaletteOverride>) {
        let is_dark = Oklab::from(self.panel_bg.to_rgba()).l < 0.5;

        if explicit.is_none_or(|e| e.surface_subtle.is_none()) {
            self.surface_subtle = self.surface_step(0.045);
        }
        if explicit.is_none_or(|e| e.surface_hover.is_none()) {
            self.surface_hover = if explicit.is_some_and(|e| e.hover_bg.is_some()) { self.hover_bg } else { self.surface_step(0.065) };
        }
        if explicit.is_none_or(|e| e.hover_bg.is_none()) {
            self.hover_bg = self.surface_hover;
        }
        if explicit.is_none_or(|e| e.surface_active.is_none()) {
            self.surface_active = self.surface_step(0.105);
        }
        if explicit.is_none_or(|e| e.surface_selected.is_none()) {
            self.surface_selected = derive_surface_tint(self.panel_bg, self.accent, if is_dark { 0.16 } else { 0.12 });
        }
        if explicit.is_none_or(|e| e.border_subtle.is_none()) {
            self.border_subtle = self.surface_step(0.08);
        }
        if explicit.is_none_or(|e| e.border_default.is_none()) {
            self.border_default = if explicit.is_some_and(|e| e.border.is_some()) { self.border } else { self.surface_step(0.125) };
        }
        if explicit.is_none_or(|e| e.border.is_none()) {
            self.border = self.border_default;
        }
        if explicit.is_none_or(|e| e.border_strong.is_none()) && explicit.is_some_and(|e| e.panel_bg.is_some() || e.text.is_some()) {
            self.border_strong = self.surface_step(0.19);
        }

        // WCAG-safe foregrounds (>= 4.5:1 guaranteed by `Rgba::on_color`).
        if explicit.is_none_or(|e| e.on_primary.is_none())
            && (explicit.is_none() || explicit.is_some_and(|e| e.primary.is_some() || e.text.is_some()))
        {
            self.on_primary = on_color(self.primary);
        }
        if explicit.is_none_or(|e| e.on_accent.is_none()) {
            self.on_accent = on_color(self.accent);
        }
        if explicit.is_none_or(|e| e.on_danger.is_none()) {
            self.on_danger = on_color(self.danger);
        }
        if explicit.is_none_or(|e| e.on_warning.is_none()) {
            self.on_warning = on_color(self.warning);
        }
        if explicit.is_none_or(|e| e.on_success.is_none()) {
            self.on_success = on_color(self.status_done);
        }

        // Theme-aware tooltip text & border (fixes hardcoded dark-only #ececf1 tooltip ink).
        if explicit.is_none_or(|e| e.tooltip_text.is_none()) {
            let tt_bg = self.tooltip_bg.to_rgba();
            let candidate = Rgba::best_foreground(tt_bg, Rgba::from_u32(0x18181bff), Rgba::from_u32(0xf2f2f7ff));
            self.tooltip_text = candidate.ensure_contrast(tt_bg, 4.5).into();
        }
        if explicit.is_none_or(|e| e.tooltip_border.is_none()) {
            let tt_bg = self.tooltip_bg.to_rgba();
            let tt_fg = self.tooltip_text.to_rgba();
            self.tooltip_border = tt_bg.mix_oklab(tt_fg, 0.16).into();
        }
        if explicit.is_none_or(|e| e.toggle_knob.is_none()) {
            self.toggle_knob = hsla_hex(0xfafafc);
        }
        if explicit.is_none_or(|e| e.scrim.is_none()) && explicit.is_some_and(|e| e.panel_bg.is_some()) {
            self.scrim = Rgba::new(0.0, 0.0, 0.0, if is_dark { 0.45 } else { 0.25 }).into();
        }

        // Brand mark defaults when not explicitly overridden.
        if explicit.is_none_or(|e| e.brand_tile_bg.is_none()) {
            self.brand_tile_bg = if is_dark { hsla_hex(0xffffff) } else { hsla_hex(0x1c1c1e) };
        }
        if explicit.is_none_or(|e| e.brand_mark_dark.is_none()) {
            self.brand_mark_dark = [hsla_hex(0xaeb7bd), hsla_hex(0xffffff), hsla_hex(0xd0d4d8)];
        }
        if explicit.is_none_or(|e| e.brand_mark_light.is_none()) {
            self.brand_mark_light = [hsla_hex(0x56565e), hsla_hex(0x1c1c1e), hsla_hex(0x3a3a40)];
        }

        // Hue-steered OKLCH agent roles.
        if explicit.is_none_or(|e| e.agent_roles.is_none()) {
            self.agent_roles = derive_agent_roles(self.panel_bg, self.accent, self.pink, self.teal, self.indigo, self.orange, self.purple);
        }
    }

    /// Re-derive OKLab semantic state tokens, WCAG foregrounds, tooltip contrast,
    /// and hue-steered agent roles during a partial [`Refineable::refine`] call
    /// **only** when an upstream input token changed in `r`, so unrelated partial
    /// overrides (e.g. overriding only `syntax.keyword`) never clobber custom
    /// tokens already set on the base theme.
    fn derive_semantic_tokens_for_refinement(&mut self, r: &ThemePaletteOverride) {
        let is_dark = Oklab::from(self.panel_bg.to_rgba()).l < 0.5;
        let surface_inputs = r.panel_bg.is_some() || r.text.is_some();

        if r.surface_subtle.is_none() && surface_inputs {
            self.surface_subtle = self.surface_step(0.045);
        }
        match (r.surface_hover.is_some(), r.hover_bg.is_some()) {
            (true, false) => self.hover_bg = self.surface_hover,
            (false, true) => self.surface_hover = self.hover_bg,
            (false, false) if surface_inputs => {
                self.surface_hover = self.surface_step(0.065);
                self.hover_bg = self.surface_hover;
            }
            _ => {}
        }
        if r.surface_active.is_none() && surface_inputs {
            self.surface_active = self.surface_step(0.105);
        }
        if r.surface_selected.is_none() && (r.panel_bg.is_some() || r.accent.is_some()) {
            self.surface_selected = derive_surface_tint(self.panel_bg, self.accent, if is_dark { 0.16 } else { 0.12 });
        }
        if r.border_subtle.is_none() && surface_inputs {
            self.border_subtle = self.surface_step(0.08);
        }
        match (r.border_default.is_some(), r.border.is_some()) {
            (true, false) => self.border = self.border_default,
            (false, true) => self.border_default = self.border,
            (false, false) if surface_inputs => {
                self.border_default = self.surface_step(0.125);
                self.border = self.border_default;
            }
            _ => {}
        }
        if r.border_strong.is_none() && surface_inputs {
            self.border_strong = self.surface_step(0.19);
        }

        // WCAG-safe foregrounds re-derive only when their backing fill changed.
        if r.on_primary.is_none() && (r.primary.is_some() || r.text.is_some()) {
            self.on_primary = on_color(self.primary);
        }
        if r.on_accent.is_none() && r.accent.is_some() {
            self.on_accent = on_color(self.accent);
        }
        if r.on_danger.is_none() && (r.danger.is_some() || r.red.is_some()) {
            self.on_danger = on_color(self.danger);
        }
        if r.on_warning.is_none() && (r.warning.is_some() || r.yellow.is_some()) {
            self.on_warning = on_color(self.warning);
        }
        if r.on_success.is_none() && (r.status_done.is_some() || r.green.is_some()) {
            self.on_success = on_color(self.status_done);
        }

        let tooltip_text_changed = if r.tooltip_text.is_none() && r.tooltip_bg.is_some() {
            let tt_bg = self.tooltip_bg.to_rgba();
            let candidate = Rgba::best_foreground(tt_bg, Rgba::from_u32(0x18181bff), Rgba::from_u32(0xf2f2f7ff));
            self.tooltip_text = candidate.ensure_contrast(tt_bg, 4.5).into();
            true
        } else {
            r.tooltip_text.is_some()
        };
        if r.tooltip_border.is_none() && (r.tooltip_bg.is_some() || tooltip_text_changed) {
            let tt_bg = self.tooltip_bg.to_rgba();
            let tt_fg = self.tooltip_text.to_rgba();
            self.tooltip_border = tt_bg.mix_oklab(tt_fg, 0.16).into();
        }
        if r.scrim.is_none() && r.panel_bg.is_some() {
            self.scrim = Rgba::new(0.0, 0.0, 0.0, if is_dark { 0.45 } else { 0.25 }).into();
        }
        if r.brand_tile_bg.is_none() && r.panel_bg.is_some() {
            self.brand_tile_bg = if is_dark { hsla_hex(0xffffff) } else { hsla_hex(0x1c1c1e) };
        }

        let role_inputs = r.panel_bg.is_some()
            || r.accent.is_some()
            || r.pink.is_some()
            || r.teal.is_some()
            || r.indigo.is_some()
            || r.orange.is_some()
            || r.purple.is_some();
        if r.agent_roles.is_none() && role_inputs {
            self.agent_roles = derive_agent_roles(self.panel_bg, self.accent, self.pink, self.teal, self.indigo, self.orange, self.purple);
        }
    }

    /// Apply a user accent choice (`Settings › Appearance › Accent colour`)
    /// without overwriting the literal semantic `blue` hue.
    pub fn apply_accent(&mut self, accent: Accent, appearance: Appearance) {
        if accent == Accent::Blue {
            return;
        }
        let color = accent.color(appearance);
        self.accent = color;
        self.accent_tint = with_alpha(color, 0x24);
        self.accent_border = with_alpha(color, 0x80);
        self.on_accent = on_color(color);
        self.link = color;
        self.surface_selected = derive_surface_tint(self.panel_bg, color, if appearance.is_dark() { 0.16 } else { 0.12 });
        self.terminal_selection = with_alpha(color, 0x48);
        // Re-steer agent roles if any role hue now sits too close to the chosen accent.
        self.agent_roles = derive_agent_roles(self.panel_bg, self.accent, self.pink, self.teal, self.indigo, self.orange, self.purple);
    }

    /// Shift diff-added green toward distinguishable cyan/blue in OKLCH for
    /// red-green color-vision accessibility (`appearance.color_blind_mode`).
    pub fn apply_color_blind_mode(&mut self) {
        let bg = self.panel_bg.to_rgba();
        // ~228° (sky-cyan/blue) is cleanly distinct from red/orange for deuteranopia & protanopia.
        const ADDED_HUE_RAD: f32 = 228.0_f32.to_radians();
        const DELETED_HUE_RAD: f32 = 34.0_f32.to_radians();

        let shift_hue = |c: Hsla, target_rad: f32, min_contrast: f32| -> Hsla {
            let shifted = c.to_rgba().with_hue_oklch(target_rad).ensure_contrast(bg, min_contrast);
            shifted.into()
        };

        self.git_added = shift_hue(self.git_added, ADDED_HUE_RAD, 4.5);
        self.added_ink = shift_hue(self.added_ink, ADDED_HUE_RAD, 4.5);
        self.status_done = shift_hue(self.status_done, ADDED_HUE_RAD, 4.5);
        self.flow.done = shift_hue(self.flow.done, ADDED_HUE_RAD, 3.0);
        self.flow.wire_yes = shift_hue(self.flow.wire_yes, ADDED_HUE_RAD, 3.0);

        self.git_deleted = shift_hue(self.git_deleted, DELETED_HUE_RAD, 4.5);
        self.removed_text = shift_hue(self.removed_text, DELETED_HUE_RAD, 4.5);
        self.removed_code = shift_hue(self.removed_code, DELETED_HUE_RAD, 4.5);
        self.flow.failed = shift_hue(self.flow.failed, DELETED_HUE_RAD, 3.0);
        self.flow.wire_no = shift_hue(self.flow.wire_no, DELETED_HUE_RAD, 3.0);

        self.on_success = on_color(self.status_done);
        self.on_danger = on_color(self.danger);
    }

    /// Auto-derive all Dove-specific sub-palettes (`flow`, `flame`, diff surfaces,
    /// semantic states, and `agent_roles`) in OKLab so an imported VS Code or Zed
    /// theme looks cohesive across Code, Agents, Changes, Run, Flows, and Profiler.
    pub fn derive_cohesive_dove_tokens(&mut self, appearance: Appearance) {
        self.derive_cohesive_dove_tokens_with_explicit(appearance, None);
    }

    /// Same as [`Self::derive_cohesive_dove_tokens`], while preserving any semantic
    /// tokens recorded as explicitly imported in `explicit`.
    pub(crate) fn derive_cohesive_dove_tokens_with_explicit(&mut self, appearance: Appearance, explicit: Option<&ThemePaletteOverride>) {
        // Derive missing semantic surfaces/borders/foregrounds first so Flow and
        // Flame sub-palettes below read the imported theme's final tokens rather
        // than stale defaults, while preserving every token explicitly imported.
        self.derive_semantic_tokens(explicit);

        let is_dark = appearance.is_dark();
        let bg = self.panel_bg.to_rgba();
        let chrome = self.chrome_bg.to_rgba();

        self.warning_surface = derive_surface_tint(self.panel_bg, self.warning, if is_dark { 0.16 } else { 0.14 });
        self.error_surface = derive_surface_tint(self.panel_bg, self.danger, if is_dark { 0.16 } else { 0.12 });
        self.removed_text = self.danger.to_rgba().mix_oklab(self.text.to_rgba(), 0.25).ensure_contrast(bg, 4.5).into();
        self.removed_code = self.danger.to_rgba().mix_oklab(self.text.to_rgba(), 0.15).ensure_contrast(bg, 4.5).into();
        self.added_ink = self.git_added.to_rgba().mix_oklab(self.text.to_rgba(), 0.20).ensure_contrast(bg, 4.5).into();
        self.error_text = self.danger.to_rgba().ensure_contrast(bg, 4.5).into();
        self.struck_text = self.text_muted.to_rgba().mix_oklab(self.danger.to_rgba(), 0.25).into();
        self.step_done = self.text_secondary;
        self.flag_ink = on_color(self.pink);

        // Cohesive Flow editor palette derived via OKLab.
        self.flow.canvas_bg = self.panel_bg;
        self.flow.chrome_bg = self.chrome_bg;
        self.flow.grid_minor = self.surface_step(0.03);
        self.flow.grid_major = self.surface_step(0.06);
        self.flow.node_bg = self.raised_bg;
        self.flow.node_bg_selected = derive_surface_tint(self.raised_bg, self.accent, if is_dark { 0.18 } else { 0.14 });
        self.flow.node_border = self.border_default;
        self.flow.node_shadow = Rgba::new(0.0, 0.0, 0.0, if is_dark { 0.44 } else { 0.14 }).into();
        self.flow.chip_bg = self.well_bg;
        self.flow.tool_chip_bg = self.surface_subtle;
        self.flow.head_agent = with_alpha(self.pink, 0x29);
        self.flow.head_control = with_alpha(self.purple, 0x29);
        self.flow.head_tool = with_alpha(self.blue, 0x29);
        self.flow.head_trigger = with_alpha(self.green, 0x29);
        self.flow.head_output = with_alpha(self.yellow, 0x29);
        self.flow.icon_control = self.purple;
        self.flow.icon_tool = self.blue;
        self.flow.icon_trigger = self.green;
        self.flow.icon_output = self.yellow;
        self.flow.exec = self.code_text;
        self.flow.delegate = self.pink;
        self.flow.data = self.blue;
        self.flow.talk = self.purple;
        self.flow.pin_text = self.teal;
        self.flow.pin_files = self.green;
        self.flow.pin_yesno = self.orange;
        self.flow.pin_list = self.indigo;
        self.flow.ask = self.text_secondary;
        self.flow.wire_yes = self.green;
        self.flow.wire_no = self.red;
        self.flow.ai = self.purple;
        self.flow.grey = self.text_muted;
        self.flow.port_fill = self.chrome_bg;
        self.flow.selection = self.accent;
        self.flow.marquee_fill = with_alpha(self.accent, 0x1a);
        self.flow.pill_bg = self.panel_bg;
        self.flow.pill_border = with_alpha(self.text_muted, 0x80);
        self.flow.legend_bg = chrome.with_alpha(0.92).into();
        self.flow.legend_border = self.border_subtle;
        self.flow.badge_bg = self.surface_active;
        self.flow.running = self.accent;
        self.flow.done = self.status_done;
        self.flow.failed = self.danger;
        self.flow.queued = self.text_muted;

        // Cohesive Profiler flame graph palette derived via OKLab.
        let bar = |hue: Hsla| -> Hsla {
            let lch = Oklch::from(Oklab::from(hue.to_rgba()));
            let target_l = if is_dark { 0.62 } else { 0.78 };
            let shifted = hue.to_rgba().shift_lightness_oklab(target_l - lch.l).with_chroma_oklch(0.75);
            shifted.into()
        };
        self.flame.system = bg.mix_oklab(self.text_muted.to_rgba(), 0.45).into();
        self.flame.hot = self.danger;
        self.flame.palette = [bar(self.teal), bar(self.blue), bar(self.yellow), bar(self.green), bar(self.purple)];
        self.flame.text = on_color(self.flame.palette[0]);
    }

    pub(crate) fn sync_syntax_palette_from_theme(&mut self) {
        if let Some(c) = self.syntax_theme.style("keyword").and_then(|s| s.color) {
            self.syntax.keyword = c;
        }
        if let Some(c) = self.syntax_theme.style("number").and_then(|s| s.color) {
            self.syntax.number = c;
        }
        if let Some(c) = self.syntax_theme.style("string").and_then(|s| s.color) {
            self.syntax.string = c;
        }
        if let Some(c) = self.syntax_theme.style("comment").and_then(|s| s.color) {
            self.syntax.comment = c;
        }
        if let Some(c) = self.syntax_theme.style("type").and_then(|s| s.color) {
            self.syntax.type_ = c;
        }
        if let Some(c) = self.syntax_theme.style("function").and_then(|s| s.color) {
            self.syntax.function = c;
        }
        if let Some(c) = self.syntax_theme.style("constant").and_then(|s| s.color) {
            self.syntax.constant = c;
        }
        if let Some(c) = self.syntax_theme.style("punctuation").and_then(|s| s.color) {
            self.syntax.punctuation = c;
        }
        if let Some(c) = self.syntax_theme.style("tag").and_then(|s| s.color) {
            self.syntax.tag = c;
        }
        if let Some(c) = self.syntax_theme.style("attribute").and_then(|s| s.color) {
            self.syntax.attribute = c;
        }
        if let Some(c) = self.syntax_theme.style("title").and_then(|s| s.color) {
            self.syntax.title = c;
        }
    }
}

/// Shortest angular distance in radians between two hues (`0..=PI`).
fn hue_distance_rad(a: f32, b: f32) -> f32 {
    let diff = (a - b).rem_euclid(std::f32::consts::TAU);
    if diff > std::f32::consts::PI { std::f32::consts::TAU - diff } else { diff }
}

/// Steer agent role hues in OKLCH so every role has legible contrast against
/// `panel_bg` and avoids clashing with `accent` or neighboring roles.
fn derive_agent_roles(panel_bg: Hsla, accent: Hsla, pink: Hsla, teal: Hsla, indigo: Hsla, orange: Hsla, purple: Hsla) -> AgentRoleColors {
    let bg = panel_bg.to_rgba();
    let accent_lch = Oklch::from(Oklab::from(accent.to_rgba()));
    let accent_chromatic = accent_lch.c > 0.04;
    const MIN_SEP: f32 = 18.0_f32.to_radians();

    let mut used_hues: Vec<f32> = Vec::with_capacity(6);
    if accent_chromatic {
        used_hues.push(accent_lch.h);
    }

    let mut steer = |seed: Hsla, fallback_deg: f32| -> Hsla {
        let mut rgba = seed.to_rgba();
        let mut lch = Oklch::from(Oklab::from(rgba));
        if lch.c < 0.04 {
            // Seed is grey/achromatic: give it a gentle chromatic hue at fallback angle.
            lch.c = 0.14;
            lch.h = fallback_deg.to_radians();
            rgba = Rgba::from(Oklab::from(lch));
        }
        // Check angular separation from accent and previously assigned roles.
        if used_hues.iter().any(|&h| hue_distance_rad(lch.h, h) < MIN_SEP) {
            let orig_h = lch.h;
            for step in 1..=12 {
                let delta = (step as f32) * 14.0_f32.to_radians();
                let plus = (orig_h + delta).rem_euclid(std::f32::consts::TAU);
                if used_hues.iter().all(|&h| hue_distance_rad(plus, h) >= MIN_SEP) {
                    rgba = rgba.with_hue_oklch(plus);
                    lch.h = plus;
                    break;
                }
                let minus = (orig_h - delta).rem_euclid(std::f32::consts::TAU);
                if used_hues.iter().all(|&h| hue_distance_rad(minus, h) >= MIN_SEP) {
                    rgba = rgba.with_hue_oklch(minus);
                    lch.h = minus;
                    break;
                }
            }
        }
        used_hues.push(lch.h);
        rgba.ensure_contrast(bg, 4.5).into()
    };

    AgentRoleColors {
        worker: steer(pink, 12.0),
        reviewer: steer(teal, 192.0),
        tester: steer(indigo, 278.0),
        lead: steer(orange, 66.0),
        ai: steer(purple, 316.0),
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
    pub color_blind_mode: bool,
}

impl Default for AppearancePrefs {
    fn default() -> Self {
        Self { code_ligatures: true, file_icons: true, agent_labels: true, color_blind_mode: false }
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
            _ => derive_vivid(self.color(appearance)),
        }
    }
}

/// Promote a deepened chromatic ink (such as light-theme accessible text inks)
/// to a vivid fill/tint hue in OKLCH without any hardcoded hex lookup table.
///
/// Achromatic colors (greys, black, white) and already-vivid colors pass through
/// unchanged.
pub fn derive_vivid(color: Hsla) -> Hsla {
    let rgba = color.to_rgba();
    let lch = Oklch::from(Oklab::from(rgba));
    if lch.c < 0.018 || lch.l >= 0.65 {
        return color;
    }
    // Lift deepened chromatic inks smoothly in OKLab lightness and gently boost
    // chroma while preserving hue and alpha.
    let target_l = (lch.l + (0.72 - lch.l) * 0.62).clamp(lch.l, 0.78);
    let lifted = rgba.shift_lightness_oklab(target_l - lch.l).with_chroma_oklch(1.12);
    Hsla::from(lifted.with_alpha(color.a))
}

/// Perceptually uniform surface tint of `hue` blended onto `bg` in OKLab.
pub fn derive_surface_tint(bg: Hsla, hue: Hsla, strength: f32) -> Hsla {
    Rgba::derive_tint_oklab(bg.to_rgba(), hue.to_rgba(), strength).into()
}

/// Ensure `fg` meets at least `min_ratio` WCAG 2.1 contrast against `bg` by
/// searching OKLab lightness while preserving hue.
pub fn ensure_contrast(fg: Hsla, bg: Hsla, min_ratio: f32) -> Hsla {
    fg.to_rgba().ensure_contrast(bg.to_rgba(), min_ratio).into()
}

/// Pick a WCAG-safe (`>= 4.5:1`) foreground ink on top of `bg`.
pub fn on_color(bg: Hsla) -> Hsla {
    bg.to_rgba().on_color().into()
}

/// Apply an alpha byte `0..=255` to `color`, promoting deepened chromatic inks
/// via [`derive_vivid`] so translucent badges and fills stay crisp on both light
/// and dark themes.
pub fn with_alpha(color: Hsla, alpha: u8) -> Hsla {
    Hsla { a: f32::from(alpha) / 255.0, ..derive_vivid(color) }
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
