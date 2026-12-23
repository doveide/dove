//! Semantic design tokens for Dove's UI kit: [`Color`], [`ElevationIndex`],
//! [`UiDensity`], [`DynamicSpacing`], [`RadiusScale`], and [`TextScale`].
//!
//! All colours resolve from the active [`Tokens`] so views never hardcode
//! theme-dependent colour values, and all spatial/typographic scales respond
//! monotonically to [`UiDensity`].

use gpui_kit::*;

use crate::theme::{Tokens, tokens};

/// Semantic colour roles resolved against the active theme [`Tokens`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    // Text & ink.
    Default,
    Secondary,
    Muted,
    Faint,
    Accent,
    OnAccent,
    Danger,
    OnDanger,
    Warning,
    OnWarning,
    Success,
    OnSuccess,
    Info,

    // Surfaces.
    Window,
    Panel,
    Raised,
    Subtle,
    Hover,
    Active,
    Selected,
    Input,
    Popover,
    Sheet,
    Card,
    TooltipBg,
    TooltipText,
    Scrim,

    // Borders.
    BorderSubtle,
    BorderDefault,
    BorderStrong,
    AccentBorder,
    Hairline,

    // Palette accents.
    Red,
    Yellow,
    Green,
    Blue,
    Pink,
    Teal,
    Indigo,
    Purple,
    Orange,
}

impl Color {
    /// Every semantic colour role in canonical display order.
    pub const ALL: &'static [Color] = &[
        // Text & Ink
        Color::Default,
        Color::Secondary,
        Color::Muted,
        Color::Faint,
        Color::Accent,
        Color::OnAccent,
        Color::Danger,
        Color::OnDanger,
        Color::Warning,
        Color::OnWarning,
        Color::Success,
        Color::OnSuccess,
        Color::Info,
        // Surfaces
        Color::Window,
        Color::Panel,
        Color::Raised,
        Color::Subtle,
        Color::Hover,
        Color::Active,
        Color::Selected,
        Color::Input,
        Color::Popover,
        Color::Sheet,
        Color::Card,
        Color::TooltipBg,
        Color::TooltipText,
        Color::Scrim,
        // Borders
        Color::BorderSubtle,
        Color::BorderDefault,
        Color::BorderStrong,
        Color::AccentBorder,
        Color::Hairline,
        // Palette
        Color::Red,
        Color::Yellow,
        Color::Green,
        Color::Blue,
        Color::Pink,
        Color::Teal,
        Color::Indigo,
        Color::Purple,
        Color::Orange,
    ];

    /// Resolve this semantic role into a concrete GPUI [`Hsla`] using `t`.
    pub fn resolve(self, t: &Tokens) -> Hsla {
        match self {
            // Text & Ink
            Color::Default => t.text,
            Color::Secondary => t.text_secondary,
            Color::Muted => t.text_muted,
            Color::Faint => t.text_faint,
            Color::Accent => t.accent,
            Color::OnAccent => t.on_accent,
            Color::Danger => t.danger,
            Color::OnDanger => t.on_danger,
            Color::Warning => t.warning,
            Color::OnWarning => t.on_warning,
            Color::Success => t.status_done,
            Color::OnSuccess => t.on_success,
            Color::Info => t.blue,
            // Surfaces
            Color::Window => t.window_bg,
            Color::Panel => t.panel_bg,
            Color::Raised => t.raised_bg,
            Color::Subtle => t.surface_subtle,
            Color::Hover => t.surface_hover,
            Color::Active => t.surface_active,
            Color::Selected => t.surface_selected,
            Color::Input => t.input_bg,
            Color::Popover => t.popover_bg,
            Color::Sheet => t.sheet_bg,
            Color::Card => t.card_bg,
            Color::TooltipBg => t.tooltip_bg,
            Color::TooltipText => t.tooltip_text,
            Color::Scrim => t.scrim,
            // Borders
            Color::BorderSubtle => t.border_subtle,
            Color::BorderDefault => t.border_default,
            Color::BorderStrong => t.border_strong,
            Color::AccentBorder => t.accent_border,
            Color::Hairline => t.hairline,
            // Palette
            Color::Red => t.red,
            Color::Yellow => t.yellow,
            Color::Green => t.green,
            Color::Blue => t.blue,
            Color::Pink => t.pink,
            Color::Teal => t.teal,
            Color::Indigo => t.indigo,
            Color::Purple => t.purple,
            Color::Orange => t.orange,
        }
    }

    /// Resolve directly from the active GPUI [`App`] theme tokens.
    pub fn hsla(self, cx: &App) -> Hsla {
        self.resolve(&tokens(cx))
    }

    /// Human-readable token name for developer tools and Component Preview.
    pub fn name(self) -> &'static str {
        match self {
            Color::Default => "Default",
            Color::Secondary => "Secondary",
            Color::Muted => "Muted",
            Color::Faint => "Faint",
            Color::Accent => "Accent",
            Color::OnAccent => "OnAccent",
            Color::Danger => "Danger",
            Color::OnDanger => "OnDanger",
            Color::Warning => "Warning",
            Color::OnWarning => "OnWarning",
            Color::Success => "Success",
            Color::OnSuccess => "OnSuccess",
            Color::Info => "Info",
            Color::Window => "Window",
            Color::Panel => "Panel",
            Color::Raised => "Raised",
            Color::Subtle => "Subtle",
            Color::Hover => "Hover",
            Color::Active => "Active",
            Color::Selected => "Selected",
            Color::Input => "Input",
            Color::Popover => "Popover",
            Color::Sheet => "Sheet",
            Color::Card => "Card",
            Color::TooltipBg => "TooltipBg",
            Color::TooltipText => "TooltipText",
            Color::Scrim => "Scrim",
            Color::BorderSubtle => "BorderSubtle",
            Color::BorderDefault => "BorderDefault",
            Color::BorderStrong => "BorderStrong",
            Color::AccentBorder => "AccentBorder",
            Color::Hairline => "Hairline",
            Color::Red => "Red",
            Color::Yellow => "Yellow",
            Color::Green => "Green",
            Color::Blue => "Blue",
            Color::Pink => "Pink",
            Color::Teal => "Teal",
            Color::Indigo => "Indigo",
            Color::Purple => "Purple",
            Color::Orange => "Orange",
        }
    }

    /// Semantic category for grouping in Component Preview.
    pub fn group(self) -> &'static str {
        match self {
            Color::Default
            | Color::Secondary
            | Color::Muted
            | Color::Faint
            | Color::Accent
            | Color::OnAccent
            | Color::Danger
            | Color::OnDanger
            | Color::Warning
            | Color::OnWarning
            | Color::Success
            | Color::OnSuccess
            | Color::Info => "Text & Ink",
            Color::Window
            | Color::Panel
            | Color::Raised
            | Color::Subtle
            | Color::Hover
            | Color::Active
            | Color::Selected
            | Color::Input
            | Color::Popover
            | Color::Sheet
            | Color::Card
            | Color::TooltipBg
            | Color::TooltipText
            | Color::Scrim => "Surfaces",
            Color::BorderSubtle | Color::BorderDefault | Color::BorderStrong | Color::AccentBorder | Color::Hairline => "Borders",
            Color::Red
            | Color::Yellow
            | Color::Green
            | Color::Blue
            | Color::Pink
            | Color::Teal
            | Color::Indigo
            | Color::Purple
            | Color::Orange => "Palette",
        }
    }
}

/// Surface elevation tiers, ordered from window chrome up to modal dialogs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ElevationIndex {
    /// Base window chrome and outer workspace backdrop.
    Background,
    /// Recessed or inline card surface sitting on the window background.
    Surface,
    /// Primary content surface (code editor, document canvas, panels).
    EditorSurface,
    /// Floating popovers, menus, and dropdown panels.
    ElevatedSurface,
    /// Top-most modal dialogs and sheets above a scrim.
    ModalSurface,
}

impl ElevationIndex {
    /// Every elevation tier ordered lowest to highest.
    pub const ALL: &'static [ElevationIndex] = &[
        ElevationIndex::Background,
        ElevationIndex::Surface,
        ElevationIndex::EditorSurface,
        ElevationIndex::ElevatedSurface,
        ElevationIndex::ModalSurface,
    ];

    /// Display name for developer tooling and Component Preview.
    pub fn name(self) -> &'static str {
        match self {
            ElevationIndex::Background => "Background",
            ElevationIndex::Surface => "Surface",
            ElevationIndex::EditorSurface => "EditorSurface",
            ElevationIndex::ElevatedSurface => "ElevatedSurface",
            ElevationIndex::ModalSurface => "ModalSurface",
        }
    }

    /// Short description of when this elevation tier is used.
    pub fn description(self) -> &'static str {
        match self {
            ElevationIndex::Background => "Window chrome and outer workspace frame",
            ElevationIndex::Surface => "Grouped cards and subtle container surfaces",
            ElevationIndex::EditorSurface => "Primary panels, code editors, and sidebars",
            ElevationIndex::ElevatedSurface => "Floating menus, popovers, and dropdowns",
            ElevationIndex::ModalSurface => "Modal dialogs and sheets above a scrim",
        }
    }

    /// Background colour for this elevation tier.
    pub fn bg(self, t: &Tokens) -> Hsla {
        match self {
            ElevationIndex::Background => Color::Window.resolve(t),
            ElevationIndex::Surface => Color::Card.resolve(t),
            ElevationIndex::EditorSurface => Color::Panel.resolve(t),
            ElevationIndex::ElevatedSurface => Color::Raised.resolve(t),
            ElevationIndex::ModalSurface => Color::Popover.resolve(t),
        }
    }

    /// Optional hairline border colour for this elevation tier.
    pub fn border(self, t: &Tokens) -> Option<Hsla> {
        match self {
            ElevationIndex::Background => None,
            ElevationIndex::Surface => Some(Color::BorderSubtle.resolve(t)),
            ElevationIndex::EditorSurface => Some(Color::BorderSubtle.resolve(t)),
            ElevationIndex::ElevatedSurface => Some(Color::BorderDefault.resolve(t)),
            ElevationIndex::ModalSurface => Some(Color::BorderStrong.resolve(t)),
        }
    }

    /// Theme-aware drop shadows for this elevation tier.
    pub fn shadows(self, t: &Tokens) -> Vec<BoxShadow> {
        match self {
            ElevationIndex::Background | ElevationIndex::Surface | ElevationIndex::EditorSurface => Vec::new(),
            ElevationIndex::ElevatedSurface => vec![t.drop_shadow(12., 32., 0xb0)],
            ElevationIndex::ModalSurface => vec![t.drop_shadow(18., 44., 0xc8)],
        }
    }

    /// Apply this tier's background, optional 1px border, and shadows to `el`.
    pub fn apply<E: Styled>(self, el: E, t: &Tokens) -> E {
        let el = el.bg(self.bg(t));
        let el = match self.border(t) {
            Some(border) => el.border_1().border_color(border),
            None => el,
        };
        let shadows = self.shadows(t);
        if shadows.is_empty() { el } else { el.shadow(shadows) }
    }
}

/// UI spacing and typography density mode, wired to `appearance.density`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UiDensity {
    Compact,
    #[default]
    Default,
    Comfortable,
}

impl UiDensity {
    /// All density modes in ascending spacing order.
    pub const ALL: &'static [UiDensity] = &[UiDensity::Compact, UiDensity::Default, UiDensity::Comfortable];

    /// Parse `appearance.density` setting values (backward-compatible with
    /// `"compact"`, `"default"`, and `"comfortable"`).
    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "compact" => UiDensity::Compact,
            "comfortable" => UiDensity::Comfortable,
            _ => UiDensity::Default,
        }
    }

    /// Canonical setting string stored in `appearance.density`.
    pub fn as_id(self) -> &'static str {
        match self {
            UiDensity::Compact => "compact",
            UiDensity::Default => "default",
            UiDensity::Comfortable => "comfortable",
        }
    }

    /// User-facing label.
    pub fn label(self) -> &'static str {
        match self {
            UiDensity::Compact => "Compact",
            UiDensity::Default => "Default",
            UiDensity::Comfortable => "Comfortable",
        }
    }

    /// Active density from the current theme [`Tokens`].
    pub fn current(cx: &App) -> Self {
        tokens(cx).density
    }
}

/// Density-scaled spacing ramp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DynamicSpacing {
    Base00,
    Base02,
    Base04,
    Base06,
    Base08,
    Base12,
    Base16,
    Base20,
    Base24,
    Base32,
}

impl DynamicSpacing {
    /// Every spacing stop in ascending order.
    pub const ALL: &'static [DynamicSpacing] = &[
        DynamicSpacing::Base00,
        DynamicSpacing::Base02,
        DynamicSpacing::Base04,
        DynamicSpacing::Base06,
        DynamicSpacing::Base08,
        DynamicSpacing::Base12,
        DynamicSpacing::Base16,
        DynamicSpacing::Base20,
        DynamicSpacing::Base24,
        DynamicSpacing::Base32,
    ];

    /// Display name for developer tooling.
    pub fn name(self) -> &'static str {
        match self {
            DynamicSpacing::Base00 => "Base00",
            DynamicSpacing::Base02 => "Base02",
            DynamicSpacing::Base04 => "Base04",
            DynamicSpacing::Base06 => "Base06",
            DynamicSpacing::Base08 => "Base08",
            DynamicSpacing::Base12 => "Base12",
            DynamicSpacing::Base16 => "Base16",
            DynamicSpacing::Base20 => "Base20",
            DynamicSpacing::Base24 => "Base24",
            DynamicSpacing::Base32 => "Base32",
        }
    }

    fn raw_px(self, density: UiDensity) -> f32 {
        let (compact, default, comfortable) = match self {
            DynamicSpacing::Base00 => (0., 0., 0.),
            DynamicSpacing::Base02 => (1., 2., 3.),
            DynamicSpacing::Base04 => (3., 4., 5.),
            DynamicSpacing::Base06 => (4., 6., 8.),
            DynamicSpacing::Base08 => (6., 8., 10.),
            DynamicSpacing::Base12 => (9., 12., 15.),
            DynamicSpacing::Base16 => (12., 16., 20.),
            DynamicSpacing::Base20 => (16., 20., 24.),
            DynamicSpacing::Base24 => (18., 24., 28.),
            DynamicSpacing::Base32 => (24., 32., 40.),
        };
        match density {
            UiDensity::Compact => compact,
            UiDensity::Default => default,
            UiDensity::Comfortable => comfortable,
        }
    }

    /// Spacing in [`Pixels`] at `density`.
    pub fn px(self, density: UiDensity) -> Pixels {
        px(self.raw_px(density))
    }

    /// Spacing in [`Rems`] (relative to 16px root) at `density`.
    pub fn rems(self, density: UiDensity) -> Rems {
        rems(self.raw_px(density) / 16.0)
    }

    /// Convenience shortcut resolving against `t.density`.
    pub fn of(self, t: &Tokens) -> Pixels {
        self.px(t.density)
    }
}

/// Density-scaled corner radius ramp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RadiusScale {
    None,
    Xs,
    Sm,
    Md,
    Lg,
    Xl,
    Full,
}

impl RadiusScale {
    /// Every radius stop in ascending order.
    pub const ALL: &'static [RadiusScale] =
        &[RadiusScale::None, RadiusScale::Xs, RadiusScale::Sm, RadiusScale::Md, RadiusScale::Lg, RadiusScale::Xl, RadiusScale::Full];

    /// Display name for developer tooling.
    pub fn name(self) -> &'static str {
        match self {
            RadiusScale::None => "None",
            RadiusScale::Xs => "Xs",
            RadiusScale::Sm => "Sm",
            RadiusScale::Md => "Md",
            RadiusScale::Lg => "Lg",
            RadiusScale::Xl => "Xl",
            RadiusScale::Full => "Full",
        }
    }

    fn raw_px(self, density: UiDensity) -> f32 {
        let (compact, default, comfortable) = match self {
            RadiusScale::None => (0., 0., 0.),
            RadiusScale::Xs => (3., 4., 4.),
            RadiusScale::Sm => (4., 5., 6.),
            RadiusScale::Md => (5., 6., 7.),
            RadiusScale::Lg => (6., 8., 10.),
            RadiusScale::Xl => (8., 10., 12.),
            RadiusScale::Full => (9999., 9999., 9999.),
        };
        match density {
            UiDensity::Compact => compact,
            UiDensity::Default => default,
            UiDensity::Comfortable => comfortable,
        }
    }

    /// Radius in [`Pixels`] at `density`.
    pub fn px(self, density: UiDensity) -> Pixels {
        px(self.raw_px(density))
    }

    /// Radius in [`Rems`] (relative to 16px root) at `density`.
    pub fn rems(self, density: UiDensity) -> Rems {
        rems(self.raw_px(density) / 16.0)
    }

    /// Convenience shortcut resolving against `t.density`.
    pub fn of(self, t: &Tokens) -> Pixels {
        self.px(t.density)
    }
}

/// Density-scaled typographic ramp for UI and monospace text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextScale {
    Xs,
    Sm,
    Base,
    Md,
    Lg,
    Xl,
    Title,
    Mono,
    MonoSm,
}

impl TextScale {
    /// Every typographic stop in canonical display order.
    pub const ALL: &'static [TextScale] = &[
        TextScale::Xs,
        TextScale::Sm,
        TextScale::Base,
        TextScale::Md,
        TextScale::Lg,
        TextScale::Xl,
        TextScale::Title,
        TextScale::Mono,
        TextScale::MonoSm,
    ];

    /// Display name for developer tooling.
    pub fn name(self) -> &'static str {
        match self {
            TextScale::Xs => "Xs",
            TextScale::Sm => "Sm",
            TextScale::Base => "Base",
            TextScale::Md => "Md",
            TextScale::Lg => "Lg",
            TextScale::Xl => "Xl",
            TextScale::Title => "Title",
            TextScale::Mono => "Mono",
            TextScale::MonoSm => "MonoSm",
        }
    }

    fn raw_px(self, density: UiDensity) -> f32 {
        let (compact, default, comfortable) = match self {
            TextScale::Xs => (10., 10.5, 11.),
            TextScale::Sm => (11., 11.5, 12.),
            TextScale::Base => (12., 12.5, 13.),
            TextScale::Md => (12.5, 13., 14.),
            TextScale::Lg => (14., 15., 16.),
            TextScale::Xl => (16., 18., 19.),
            TextScale::Title => (18., 20., 22.),
            TextScale::Mono => (11.5, 12.5, 13.),
            TextScale::MonoSm => (10., 11., 11.5),
        };
        match density {
            UiDensity::Compact => compact,
            UiDensity::Default => default,
            UiDensity::Comfortable => comfortable,
        }
    }

    fn raw_line_height(self, density: UiDensity) -> f32 {
        let (compact, default, comfortable) = match self {
            TextScale::Xs => (13., 14., 15.),
            TextScale::Sm => (14., 15., 16.),
            TextScale::Base => (15., 17., 18.),
            TextScale::Md => (16., 18., 20.),
            TextScale::Lg => (19., 21., 23.),
            TextScale::Xl => (22., 24., 26.),
            TextScale::Title => (22., 24., 28.),
            TextScale::Mono => (16., 18., 20.),
            TextScale::MonoSm => (14., 15., 16.),
        };
        match density {
            UiDensity::Compact => compact,
            UiDensity::Default => default,
            UiDensity::Comfortable => comfortable,
        }
    }

    /// Font size in [`Pixels`] at `density`.
    pub fn px(self, density: UiDensity) -> Pixels {
        px(self.raw_px(density))
    }

    /// Font size in [`Rems`] (relative to 16px root) at `density`.
    pub fn size(self, density: UiDensity) -> Rems {
        rems(self.raw_px(density) / 16.0)
    }

    /// Line height in [`Pixels`] at `density`.
    pub fn line_height(self, density: UiDensity) -> Pixels {
        px(self.raw_line_height(density))
    }

    /// Convenience shortcut resolving font size against `t.density`.
    pub fn of(self, t: &Tokens) -> Pixels {
        self.px(t.density)
    }

    /// Whether this stop uses the monospace font family.
    pub fn is_mono(self) -> bool {
        matches!(self, TextScale::Mono | TextScale::MonoSm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_theme::{AppearancePrefs, ThemeRegistry};
    use std::prelude::rust_2024::test;

    fn tokens_for_builtin(id: &str) -> Tokens {
        let reg = ThemeRegistry::with_builtins();
        let spec = reg.get(id).unwrap_or_else(|| panic!("builtin theme {id} should exist"));
        Tokens::from_spec(spec, AppearancePrefs::default(), 1)
    }

    #[test]
    fn color_resolves_cleanly_across_dark_light_gruvbox_and_ayu() {
        for id in ["dark", "light", "gruvbox-dark", "ayu-light"] {
            let t = tokens_for_builtin(id);
            for &role in Color::ALL {
                let c = role.resolve(&t);
                assert!(c.h.is_finite() && c.s.is_finite() && c.l.is_finite() && c.a.is_finite(), "{id}: {role:?} non-finite");
                assert!(!role.name().is_empty());
                assert!(!role.group().is_empty());
            }
            // Semantic foreground/background pairs maintain readable contrast.
            let pairs = [
                (Color::Accent, Color::OnAccent),
                (Color::Danger, Color::OnDanger),
                (Color::Warning, Color::OnWarning),
                (Color::Success, Color::OnSuccess),
                (Color::TooltipBg, Color::TooltipText),
            ];
            for (bg_role, fg_role) in pairs {
                let bg = crate::types_compat::hsla_from_gpui(bg_role.resolve(&t)).to_rgba();
                let fg = crate::types_compat::hsla_from_gpui(fg_role.resolve(&t)).to_rgba();
                let cr = bg.contrast_ratio(fg);
                assert!(cr >= 3.0, "{id}: pair ({bg_role:?}, {fg_role:?}) contrast too low: {cr:.2}");
            }
        }
    }

    #[test]
    fn elevation_index_progresses_borders_and_shadows() {
        for id in ["dark", "light", "gruvbox-dark", "ayu-light"] {
            let t = tokens_for_builtin(id);
            assert!(ElevationIndex::Background.border(&t).is_none());
            assert!(ElevationIndex::Surface.border(&t).is_some());
            assert!(ElevationIndex::EditorSurface.border(&t).is_some());
            assert!(ElevationIndex::ElevatedSurface.border(&t).is_some());
            assert!(ElevationIndex::ModalSurface.border(&t).is_some());

            assert!(ElevationIndex::Background.shadows(&t).is_empty());
            assert!(ElevationIndex::Surface.shadows(&t).is_empty());
            assert!(ElevationIndex::EditorSurface.shadows(&t).is_empty());

            let elev_shadows = ElevationIndex::ElevatedSurface.shadows(&t);
            let modal_shadows = ElevationIndex::ModalSurface.shadows(&t);
            assert_eq!(elev_shadows.len(), 1);
            assert_eq!(modal_shadows.len(), 1);
            assert!(
                f32::from(modal_shadows[0].blur_radius) > f32::from(elev_shadows[0].blur_radius),
                "{id}: ModalSurface blur should exceed ElevatedSurface blur"
            );
            assert!(
                f32::from(modal_shadows[0].offset.y) > f32::from(elev_shadows[0].offset.y),
                "{id}: ModalSurface shadow offset should exceed ElevatedSurface offset"
            );
        }
    }

    #[test]
    fn ui_density_round_trips_and_handles_legacy_values() {
        assert_eq!(UiDensity::from_id("compact"), UiDensity::Compact);
        assert_eq!(UiDensity::from_id("default"), UiDensity::Default);
        assert_eq!(UiDensity::from_id("comfortable"), UiDensity::Comfortable);
        assert_eq!(UiDensity::from_id("unknown"), UiDensity::Default);
        for &density in UiDensity::ALL {
            assert_eq!(UiDensity::from_id(density.as_id()), density);
            assert!(!density.label().is_empty());
        }
    }

    #[test]
    fn dynamic_spacing_radius_and_text_scales_are_monotonic() {
        // Monotonic across densities: Compact <= Default <= Comfortable.
        for &stop in DynamicSpacing::ALL {
            let c = f32::from(stop.px(UiDensity::Compact));
            let d = f32::from(stop.px(UiDensity::Default));
            let f = f32::from(stop.px(UiDensity::Comfortable));
            assert!(c <= d && d <= f, "DynamicSpacing::{stop:?} not monotonic across density: {c}, {d}, {f}");
            assert!((stop.rems(UiDensity::Default).0 * 16.0 - d).abs() < 1e-4);
        }
        for &stop in RadiusScale::ALL {
            let c = f32::from(stop.px(UiDensity::Compact));
            let d = f32::from(stop.px(UiDensity::Default));
            let f = f32::from(stop.px(UiDensity::Comfortable));
            assert!(c <= d && d <= f, "RadiusScale::{stop:?} not monotonic across density: {c}, {d}, {f}");
            assert!((stop.rems(UiDensity::Default).0 * 16.0 - d).abs() < 1e-4);
        }
        for &stop in TextScale::ALL {
            let c = f32::from(stop.px(UiDensity::Compact));
            let d = f32::from(stop.px(UiDensity::Default));
            let f = f32::from(stop.px(UiDensity::Comfortable));
            assert!(c <= d && d <= f, "TextScale::{stop:?} px not monotonic across density: {c}, {d}, {f}");
            let lc = f32::from(stop.line_height(UiDensity::Compact));
            let ld = f32::from(stop.line_height(UiDensity::Default));
            let lf = f32::from(stop.line_height(UiDensity::Comfortable));
            assert!(lc <= ld && ld <= lf, "TextScale::{stop:?} line_height not monotonic across density: {lc}, {ld}, {lf}");
            assert!((stop.size(UiDensity::Default).0 * 16.0 - d).abs() < 1e-4);
        }

        // Monotonic across stops at every density.
        for &density in UiDensity::ALL {
            for pair in DynamicSpacing::ALL.windows(2) {
                assert!(f32::from(pair[0].px(density)) < f32::from(pair[1].px(density)));
            }
            for pair in RadiusScale::ALL.windows(2) {
                assert!(f32::from(pair[0].px(density)) <= f32::from(pair[1].px(density)));
            }
            let ui_text = [TextScale::Xs, TextScale::Sm, TextScale::Base, TextScale::Md, TextScale::Lg, TextScale::Xl, TextScale::Title];
            for pair in ui_text.windows(2) {
                assert!(f32::from(pair[0].px(density)) < f32::from(pair[1].px(density)));
            }
            assert!(f32::from(TextScale::MonoSm.px(density)) < f32::from(TextScale::Mono.px(density)));
        }
    }
}
