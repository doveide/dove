//! GPUI renderer adapter over the GPUI-free [`dove_theme`] engine.
//!
//! Views read [`Tokens`] through [`tokens`]. All palette data, built-in and
//! user theme loading, `Refineable` overrides, dual dark/light auto-slots,
//! preview state, and safe hot-reload live in `dove-theme`; this module converts
//! those pure tokens into GPUI colors/metrics and builds `gpui-component`'s
//! [`ThemeConfig`] directly in Rust without JSON serialization round-trips.

use std::{
    path::Path,
    rc::Rc,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};

use dove_terminal::{TerminalPalette, TerminalStyle};
pub use dove_theme::{
    Accent, Appearance, AppearancePrefs, DesignMetrics, MONO_FONT, ThemeKey, ThemeMode, ThemeOverrides, ThemePalette, ThemeRegistry,
    ThemeSelection, ThemeSpec,
};
use dove_theme::{ThemeManager, ThemeReloadEvent, ThemeWatcher};
use dove_types::{FontStyle as DoveFontStyle, HighlightStyle as DoveHighlightStyle};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Theme, ThemeConfig, ThemeConfigColors, ThemeMode as ComponentThemeMode, WindowExt as _,
    highlighter::{FontStyle as HighlightFontStyle, FontWeightContent, HighlightThemeStyle, StatusColors, SyntaxColors, ThemeStyle},
    notification::{Notification, NotificationType},
    popup_style::PopupStyle,
    tooltip::TooltipDefaults,
};
use gpui_kit::*;
use serde_json::Value;

use crate::{motion, types_compat::hsla_to_gpui};

/// Miniature window preview colors for Settings › Appearance theme cards,
/// automatically derived from a theme's [`ThemePalette`].
#[derive(Clone, Copy, Debug)]
pub struct ThemePreview {
    pub side: Hsla,
    pub code: Hsla,
    pub side_line: Hsla,
    pub code_line: Hsla,
    /// The side bar's selected line.
    pub accent: Hsla,
    pub keyword: Hsla,
    pub function: Hsla,
}

impl ThemePreview {
    pub fn from_palette(palette: &ThemePalette) -> Self {
        let p = palette.preview();
        Self {
            side: hsla_to_gpui(p.side),
            code: hsla_to_gpui(p.code),
            side_line: hsla_to_gpui(p.side_line),
            code_line: hsla_to_gpui(p.code_line),
            accent: hsla_to_gpui(p.accent),
            keyword: hsla_to_gpui(p.keyword),
            function: hsla_to_gpui(p.function),
        }
    }

    /// The "Match the system" card's halves: the dark slot's code area beside
    /// the light slot's chrome surface.
    pub fn system_halves(dark_palette: &ThemePalette, light_palette: &ThemePalette) -> (Hsla, Hsla) {
        (hsla_to_gpui(dark_palette.panel_bg), hsla_to_gpui(light_palette.chrome_bg))
    }
}

/// Hue-steered OKLCH agent role colors in GPUI [`Hsla`].
#[derive(Clone, Copy, Debug)]
pub struct AgentRoleTokens {
    pub worker: Hsla,
    pub reviewer: Hsla,
    pub tester: Hsla,
    // Kept accessible for Lead/orchestrator role UI views.
    #[allow(dead_code)]
    pub lead: Hsla,
    pub ai: Hsla,
}

/// Syntax colours for the editor and markdown code blocks.
// Core fields mirror `dove_theme::SyntaxPalette`; full highlighting resolves via `palette.syntax_theme`.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SyntaxTokens {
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

/// The profiler's flame graph bars.
#[derive(Clone, Debug)]
pub struct FlameTokens {
    /// The root, runtimes, the OS and system libraries.
    pub system: Hsla,
    /// The function with the most self time.
    pub hot: Hsla,
    /// Everything else, by package or module.
    pub palette: [Hsla; 5],
    /// Labels on the bars.
    pub text: Hsla,
}

/// Flock flows' node editor and live view: canvas, node cards, wires, run states.
#[derive(Clone, Debug)]
// Some fields are read only by the rebuilt flow editor (FlowEditor); remove this when all are wired.
#[allow(dead_code)]
pub struct FlowTokens {
    pub canvas_bg: Hsla,
    pub chrome_bg: Hsla,
    pub grid_minor: Hsla,
    pub grid_major: Hsla,
    pub node_bg: Hsla,
    pub node_bg_selected: Hsla,
    pub node_border: Hsla,
    pub node_shadow: BoxShadow,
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

/// Colours of the brand file-type icons.
#[derive(Clone, Debug)]
pub struct FileTypeColors {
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

/// The glyph a file is drawn with: a brand icon from `assets/icons/filetypes`
/// or a Lucide icon.
#[derive(Clone, Copy, Debug)]
pub enum FileGlyph {
    Brand(&'static str),
    Lucide(IconName),
}

const ICON_RUST: &str = "icons/filetypes/rust.svg";
const ICON_TOML: &str = "icons/filetypes/toml.svg";
const ICON_MARKDOWN: &str = "icons/filetypes/markdown.svg";
const ICON_GIT: &str = "icons/filetypes/git.svg";
const ICON_C: &str = "icons/filetypes/c.svg";
const ICON_CPP: &str = "icons/filetypes/cplusplus.svg";
const ICON_GO: &str = "icons/filetypes/go.svg";
const ICON_CMAKE: &str = "icons/filetypes/cmake.svg";
const ICON_PYTHON: &str = "icons/filetypes/python.svg";
const ICON_TYPESCRIPT: &str = "icons/filetypes/typescript.svg";
const ICON_ZIG: &str = "icons/filetypes/zig.svg";

impl Tokens {
    /// The icon and colour for a file, by name and extension. `None` colour
    /// means the caller's text colour. Allocation-free: safe to call per row
    /// per frame.
    pub fn file_icon(&self, path: &Path) -> (FileGlyph, Option<Hsla>) {
        if !self.file_icons {
            return (FileGlyph::Lucide(IconName::File), None);
        }
        let ft = &self.filetype;
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let is = |candidate: &str| name.eq_ignore_ascii_case(candidate);
        if is(".gitignore") || is(".gitattributes") || is(".gitmodules") || is(".gitkeep") {
            return (FileGlyph::Brand(ICON_GIT), Some(ft.git));
        }
        if is("go.mod") || is("go.sum") || is("go.work") {
            return (FileGlyph::Brand(ICON_GO), Some(ft.go));
        }
        if is("CMakeLists.txt") {
            return (FileGlyph::Brand(ICON_CMAKE), Some(ft.cmake));
        }
        if is("Cargo.lock") || is("poetry.lock") {
            return (FileGlyph::Brand(ICON_TOML), Some(ft.toml));
        }
        let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
        let ext = |candidates: &[&str]| candidates.iter().any(|candidate| extension.eq_ignore_ascii_case(candidate));
        if ext(&["rs"]) {
            (FileGlyph::Brand(ICON_RUST), Some(ft.rust))
        } else if ext(&["toml"]) {
            (FileGlyph::Brand(ICON_TOML), Some(ft.toml))
        } else if ext(&["md", "markdown", "mdx"]) {
            (FileGlyph::Brand(ICON_MARKDOWN), Some(ft.markdown))
        } else if ext(&["c", "h"]) {
            (FileGlyph::Brand(ICON_C), Some(ft.c))
        } else if ext(&["cc", "cpp", "cxx", "hpp", "hh", "hxx", "inl"]) {
            (FileGlyph::Brand(ICON_CPP), Some(ft.cpp))
        } else if ext(&["go"]) {
            (FileGlyph::Brand(ICON_GO), Some(ft.go))
        } else if ext(&["cmake"]) {
            (FileGlyph::Brand(ICON_CMAKE), Some(ft.cmake))
        } else if ext(&["py", "pyi", "pyw"]) {
            (FileGlyph::Brand(ICON_PYTHON), Some(ft.python))
        } else if ext(&["ts", "tsx", "mts", "cts"]) {
            (FileGlyph::Brand(ICON_TYPESCRIPT), Some(ft.typescript))
        } else if ext(&["zig", "zon"]) {
            (FileGlyph::Brand(ICON_ZIG), Some(ft.zig))
        } else if ext(&["lock"]) {
            (FileGlyph::Lucide(IconName::Lock), None)
        } else {
            (FileGlyph::Lucide(IconName::File), None)
        }
    }
}

/// The active GPUI design tokens derived from [`ThemePalette`],
/// [`DesignMetrics`], and [`AppearancePrefs`].
#[derive(Clone, Debug)]
pub struct Tokens {
    pub key: ThemeKey,
    pub name: SharedString,
    pub dark: bool,
    /// Monotonically bumped on every theme switch, override edit, or hot-reload.
    pub revision: u64,

    // Pure GPUI-free source data.
    // Kept accessible for adapters and downstream styling crates (#491/#492).
    #[allow(dead_code)]
    pub palette: ThemePalette,
    // Kept accessible for adapters and downstream styling crates (#491/#492).
    #[allow(dead_code)]
    pub metrics: DesignMetrics,
    // Kept accessible for adapters and downstream styling crates (#491/#492).
    #[allow(dead_code)]
    pub prefs: AppearancePrefs,

    // Surfaces.
    pub window_bg: Hsla,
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
    /// Hairline around floating cards/popovers (mirrors `border_strong`).
    pub glass_border: Hsla,
    pub shadow: Hsla,
    pub scrim: Hsla,
    pub toggle_knob: Hsla,
    pub popover_bg: Hsla,
    pub sheet_bg: Hsla,
    pub popover_shadow: BoxShadow,
    pub agent_stack_bg: Hsla,
    pub agent_stack_ring: Hsla,

    // Ink.
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub line_number: Hsla,

    // Accent & WCAG-safe foregrounds.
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
    // Kept accessible for warning badge/button foregrounds across views.
    #[allow(dead_code)]
    pub on_warning: Hsla,

    // Agent / task status.
    pub status_done: Hsla,
    // Exposed on Tokens for WCAG-safe foreground text over success badges and fills.
    #[allow(dead_code)]
    pub on_success: Hsla,
    pub agent_roles: AgentRoleTokens,
    pub well_bg: Hsla,
    pub pill_bg: Hsla,

    // Git.
    pub git_added: Hsla,
    pub git_modified: Hsla,
    pub git_deleted: Hsla,
    pub git_conflict: Hsla,

    pub filetype: FileTypeColors,
    pub syntax: SyntaxTokens,
    pub flame: FlameTokens,
    pub flow: FlowTokens,

    // Terminal.
    pub terminal_ansi: [Hsla; 16],
    pub terminal_selection: Hsla,

    // Shape & dock metrics.
    pub radius_pane: Pixels,
    pub radius_control: Pixels,
    pub radius_sheet: Pixels,
    pub radius_bar: Pixels,
    pub pane_gap: Pixels,
    pub top_strip_height: Pixels,
    pub dock_bar_height: Pixels,
    pub dock_bar_width: Pixels,
    pub dock_bar_bottom: Pixels,
    pub radius_popover: Pixels,
    pub nest_card_border: Pixels,
    pub nest_card_width: Pixels,
    pub nest_card_height: Pixels,
    pub hint_bar_height: Pixels,
    pub left_dock_width: Pixels,
    pub right_dock_width: Pixels,
    pub bottom_dock_height: Pixels,
    pub left_dock_min_width: Pixels,
    pub right_dock_min_width: Pixels,
    pub bottom_dock_min_height: Pixels,

    pub flock_tile: Hsla,
    pub flock_mark: Hsla,
    pub brand_tile_bg: Hsla,
    pub brand_mark_dark: [Hsla; 3],
    pub brand_mark_light: [Hsla; 3],

    // Typography & appearance prefs.
    pub ui_font: SharedString,
    pub mono_font: SharedString,
    pub ui_size: Pixels,
    pub row_size: Pixels,
    pub status_size: Pixels,
    pub mono_size: Pixels,
    pub editor_line_height: Pixels,
    pub line_number_size: Pixels,
    pub chip_size: Pixels,
    pub terminal_line_height: f32,
    pub code_ligatures: bool,
    pub compact: bool,
    pub density: crate::kit::UiDensity,
    pub file_icons: bool,
    pub agent_labels: bool,
    // Exposed for accessibility-aware widgets and tests.
    #[allow(dead_code)]
    pub color_blind_mode: bool,
    pub avatars: [Hsla; 8],

    // Window chrome and semantic inks.
    pub chrome_bg: Hsla,
    pub hairline: Hsla,
    pub input_bg: Hsla,
    pub tooltip_bg: Hsla,
    pub tooltip_text: Hsla,
    pub tooltip_border: Hsla,
    pub mark_bg: Hsla,
    pub text_faint: Hsla,
    pub code_text: Hsla,
    pub removed_text: Hsla,
    pub removed_code: Hsla,
    pub added_ink: Hsla,
    pub card_bg: Hsla,
    pub step_done: Hsla,
    pub error_text: Hsla,
    pub struck_text: Hsla,
    pub warning_surface: Hsla,
    pub error_surface: Hsla,
    pub flag_ink: Hsla,
    pub red: Hsla,
    pub yellow: Hsla,
    pub green: Hsla,
    pub blue: Hsla,
    pub pink: Hsla,
    pub teal: Hsla,
    pub indigo: Hsla,
    pub purple: Hsla,
    pub orange: Hsla,
}

impl Tokens {
    /// Build GPUI [`Tokens`] from a resolved [`ThemeSpec`], [`AppearancePrefs`],
    /// and revision counter.
    pub fn from_spec(spec: &ThemeSpec, prefs: AppearancePrefs, revision: u64) -> Self {
        let p = &spec.palette;
        let m = &spec.metrics;
        let c = hsla_to_gpui;
        let dark = spec.key.is_dark();

        let mut window_bg = c(p.window_bg);
        let mut panel_bg = c(p.panel_bg);
        let mut popover_bg = c(p.popover_bg);
        let mut sheet_bg = c(p.sheet_bg);
        // The window and floating cards are opaque surfaces.
        for fill in [&mut window_bg, &mut panel_bg, &mut popover_bg, &mut sheet_bg] {
            fill.a = 1.0;
        }

        let border_strong = c(p.border_strong);
        let popover_shadow = shadow(0., 14., 36., if dark { hexa(0x000000b0) } else { hexa(0x00000036) });

        Self {
            key: spec.key.clone(),
            name: SharedString::from(spec.name.clone()),
            dark,
            revision,
            palette: p.clone(),
            metrics: m.clone(),
            prefs,
            window_bg,
            panel_bg,
            raised_bg: c(p.raised_bg),
            hover_bg: c(p.hover_bg),
            surface_subtle: c(p.surface_subtle),
            surface_hover: c(p.surface_hover),
            surface_active: c(p.surface_active),
            surface_selected: c(p.surface_selected),
            border: c(p.border),
            border_subtle: c(p.border_subtle),
            border_default: c(p.border_default),
            border_strong,
            glass_border: border_strong,
            shadow: c(p.shadow),
            scrim: c(p.scrim),
            toggle_knob: c(p.toggle_knob),
            popover_bg,
            sheet_bg,
            popover_shadow,
            agent_stack_bg: c(p.agent_stack_bg),
            agent_stack_ring: c(p.agent_stack_ring),
            text: c(p.text),
            text_secondary: c(p.text_secondary),
            text_muted: c(p.text_muted),
            line_number: c(p.line_number),
            accent: c(p.accent),
            accent_tint: c(p.accent_tint),
            accent_border: c(p.accent_border),
            on_accent: c(p.on_accent),
            link: c(p.link),
            primary: c(p.primary),
            on_primary: c(p.on_primary),
            danger: c(p.danger),
            on_danger: c(p.on_danger),
            warning: c(p.warning),
            on_warning: c(p.on_warning),
            status_done: c(p.status_done),
            on_success: c(p.on_success),
            agent_roles: AgentRoleTokens {
                worker: c(p.agent_roles.worker),
                reviewer: c(p.agent_roles.reviewer),
                tester: c(p.agent_roles.tester),
                lead: c(p.agent_roles.lead),
                ai: c(p.agent_roles.ai),
            },
            well_bg: c(p.well_bg),
            pill_bg: c(p.pill_bg),
            git_added: c(p.git_added),
            git_modified: c(p.git_modified),
            git_deleted: c(p.git_deleted),
            git_conflict: c(p.git_conflict),
            filetype: FileTypeColors {
                rust: c(p.filetype.rust),
                toml: c(p.filetype.toml),
                markdown: c(p.filetype.markdown),
                git: c(p.filetype.git),
                c: c(p.filetype.c),
                cpp: c(p.filetype.cpp),
                go: c(p.filetype.go),
                cmake: c(p.filetype.cmake),
                python: c(p.filetype.python),
                typescript: c(p.filetype.typescript),
                zig: c(p.filetype.zig),
            },
            syntax: SyntaxTokens {
                keyword: c(p.syntax.keyword),
                number: c(p.syntax.number),
                string: c(p.syntax.string),
                comment: c(p.syntax.comment),
                type_: c(p.syntax.type_),
                function: c(p.syntax.function),
                constant: c(p.syntax.constant),
                punctuation: c(p.syntax.punctuation),
                tag: c(p.syntax.tag),
                attribute: c(p.syntax.attribute),
                title: c(p.syntax.title),
            },
            flame: FlameTokens { system: c(p.flame.system), hot: c(p.flame.hot), palette: p.flame.palette.map(c), text: c(p.flame.text) },
            flow: FlowTokens {
                canvas_bg: c(p.flow.canvas_bg),
                chrome_bg: c(p.flow.chrome_bg),
                grid_minor: c(p.flow.grid_minor),
                grid_major: c(p.flow.grid_major),
                node_bg: c(p.flow.node_bg),
                node_bg_selected: c(p.flow.node_bg_selected),
                node_border: c(p.flow.node_border),
                node_shadow: shadow(0., 6., 16., c(p.flow.node_shadow)),
                chip_bg: c(p.flow.chip_bg),
                tool_chip_bg: c(p.flow.tool_chip_bg),
                head_agent: c(p.flow.head_agent),
                head_control: c(p.flow.head_control),
                head_tool: c(p.flow.head_tool),
                head_trigger: c(p.flow.head_trigger),
                head_output: c(p.flow.head_output),
                icon_control: c(p.flow.icon_control),
                icon_tool: c(p.flow.icon_tool),
                icon_trigger: c(p.flow.icon_trigger),
                icon_output: c(p.flow.icon_output),
                exec: c(p.flow.exec),
                delegate: c(p.flow.delegate),
                data: c(p.flow.data),
                talk: c(p.flow.talk),
                pin_text: c(p.flow.pin_text),
                pin_files: c(p.flow.pin_files),
                pin_yesno: c(p.flow.pin_yesno),
                pin_list: c(p.flow.pin_list),
                ask: c(p.flow.ask),
                wire_yes: c(p.flow.wire_yes),
                wire_no: c(p.flow.wire_no),
                ai: c(p.flow.ai),
                grey: c(p.flow.grey),
                port_fill: c(p.flow.port_fill),
                selection: c(p.flow.selection),
                marquee_fill: c(p.flow.marquee_fill),
                pill_bg: c(p.flow.pill_bg),
                pill_border: c(p.flow.pill_border),
                legend_bg: c(p.flow.legend_bg),
                legend_border: c(p.flow.legend_border),
                badge_bg: c(p.flow.badge_bg),
                running: c(p.flow.running),
                done: c(p.flow.done),
                failed: c(p.flow.failed),
                queued: c(p.flow.queued),
            },
            terminal_ansi: p.terminal_ansi.map(c),
            terminal_selection: c(p.terminal_selection),
            radius_pane: px(m.radius_pane),
            radius_control: px(m.radius_control),
            radius_sheet: px(m.radius_sheet),
            radius_bar: px(m.radius_bar),
            pane_gap: px(m.pane_gap),
            top_strip_height: px(m.top_strip_height),
            dock_bar_height: px(m.dock_bar_height),
            dock_bar_width: px(m.dock_bar_width),
            dock_bar_bottom: px(m.dock_bar_bottom),
            radius_popover: px(m.radius_popover),
            nest_card_border: px(m.nest_card_border),
            nest_card_width: px(m.nest_card_width),
            nest_card_height: px(m.nest_card_height),
            hint_bar_height: px(m.hint_bar_height),
            left_dock_width: px(m.left_dock_width),
            right_dock_width: px(m.right_dock_width),
            bottom_dock_height: px(m.bottom_dock_height),
            left_dock_min_width: px(m.left_dock_min_width),
            right_dock_min_width: px(m.right_dock_min_width),
            bottom_dock_min_height: px(m.bottom_dock_min_height),
            flock_tile: c(p.flock_tile),
            flock_mark: c(p.flock_mark),
            brand_tile_bg: c(p.brand_tile_bg),
            brand_mark_dark: p.brand_mark_dark.map(c),
            brand_mark_light: p.brand_mark_light.map(c),
            ui_font: SharedString::from(m.ui_font.clone()),
            mono_font: SharedString::from(m.mono_font.clone()),
            ui_size: px(m.ui_size),
            row_size: px(m.row_size),
            status_size: px(m.status_size),
            mono_size: px(m.mono_size),
            editor_line_height: px(m.editor_line_height),
            line_number_size: px(m.line_number_size),
            chip_size: px(m.chip_size),
            terminal_line_height: m.terminal_line_height,
            code_ligatures: prefs.code_ligatures,
            compact: m.compact,
            density: if m.compact { crate::kit::UiDensity::Compact } else { crate::kit::UiDensity::Default },
            file_icons: prefs.file_icons,
            agent_labels: prefs.agent_labels,
            color_blind_mode: prefs.color_blind_mode,
            avatars: p.avatars.map(c),
            chrome_bg: c(p.chrome_bg),
            hairline: c(p.hairline),
            input_bg: c(p.input_bg),
            tooltip_bg: c(p.tooltip_bg),
            tooltip_text: c(p.tooltip_text),
            tooltip_border: c(p.tooltip_border),
            mark_bg: c(p.mark_bg),
            text_faint: c(p.text_faint),
            code_text: c(p.code_text),
            removed_text: c(p.removed_text),
            removed_code: c(p.removed_code),
            added_ink: c(p.added_ink),
            card_bg: c(p.card_bg),
            step_done: c(p.step_done),
            error_text: c(p.error_text),
            struck_text: c(p.struck_text),
            warning_surface: c(p.warning_surface),
            error_surface: c(p.error_surface),
            flag_ink: c(p.flag_ink),
            red: c(p.red),
            yellow: c(p.yellow),
            green: c(p.green),
            blue: c(p.blue),
            pink: c(p.pink),
            teal: c(p.teal),
            indigo: c(p.indigo),
            purple: c(p.purple),
            orange: c(p.orange),
        }
    }

    /// Default built-in dark tokens (used by unit tests).
    #[cfg(test)]
    pub fn dark() -> Self {
        let reg = ThemeRegistry::with_builtins();
        Self::from_spec(reg.fallback(Appearance::Dark), AppearancePrefs::default(), 0)
    }

    /// Default built-in light tokens (used by unit tests).
    #[cfg(test)]
    pub fn light() -> Self {
        let reg = ThemeRegistry::with_builtins();
        Self::from_spec(reg.fallback(Appearance::Light), AppearancePrefs::default(), 0)
    }

    /// Perceptually uniform OKLab surface-blended overlay step (`strength` in `0.0..=1.0`).
    pub fn surface_step(&self, strength: f32) -> Hsla {
        hsla_to_gpui(self.palette.surface_step(strength))
    }

    /// Drop shadow `0 y blur` in black at `alpha` (scaled to ~30% on light themes).
    pub fn drop_shadow(&self, y: f32, blur: f32, alpha: u8) -> BoxShadow {
        let alpha = if self.dark { alpha } else { dove_theme::scale_alpha(alpha, 0.305) };
        shadow(0., y, blur, with_alpha(hex(0x000000), alpha))
    }

    /// Sunken fill in black at `alpha` (scaled to 20% on light themes).
    pub fn shade(&self, alpha: u8) -> Hsla {
        hsla_to_gpui(self.palette.shade(self.key.appearance, alpha))
    }

    /// Shadows for popovers and drawers.
    pub fn popover_shadows(&self) -> Vec<BoxShadow> {
        vec![self.popover_shadow.clone()]
    }

    /// Shadows for modal sheets.
    pub fn sheet_shadows(&self) -> Vec<BoxShadow> {
        vec![self.drop_shadow(24., 60., 0x80)]
    }

    /// A Files or Outline row's height: 24px, 20 when compact.
    pub fn tree_row(&self) -> f32 {
        if self.compact { 20. } else { 24. }
    }

    /// The editor tabs' bar: 38px, 32 when compact.
    pub fn editor_bar(&self) -> Pixels {
        px(if self.compact { 32. } else { 38. })
    }

    /// A dock panel's tab bar: 36px, 30 when compact.
    pub fn panel_bar(&self) -> Pixels {
        px(if self.compact { 30. } else { 36. })
    }

    /// The font features code is drawn with: no ligatures when they are off.
    pub fn code_features(&self) -> FontFeatures {
        if self.code_ligatures { FontFeatures::default() } else { FontFeatures::disable_ligatures() }
    }

    /// The palette the terminal draws with.
    pub fn terminal_style(&self) -> TerminalStyle {
        TerminalStyle {
            font_family: self.mono_font.clone(),
            font_size: self.mono_size,
            line_height: self.terminal_line_height,
            palette: TerminalPalette {
                foreground: self.text,
                background: self.panel_bg,
                cursor: self.text,
                selection: self.terminal_selection,
                ansi: self.terminal_ansi,
            },
        }
    }

    /// Popup menu and tooltip presentation for `gpui-component`.
    fn popup_style(&self) -> PopupStyle {
        PopupStyle {
            background: self.raised_bg,
            border: self.border_default,
            shadows: vec![self.drop_shadow(14., 36., 0xb0)],
            font_family: self.ui_font.clone(),
            menu_radius: px(10.),
            menu_padding: px(5.),
            menu_min_width: px(200.),
            menu_max_width: px(360.),
            row_height: px(26.),
            row_radius: px(6.),
            icon_size: px(14.),
            icon_color: self.text_muted,
            text: self.text,
            text_size: px(12.5),
            muted: self.text_muted,
            label_size: px(11.),
            separator: self.border_subtle,
            separator_inset: px(6.),
            highlight: self.surface_hover,
            check: self.accent,
            disabled_opacity: 0.4,
            entrance: motion::spring_pop(),
            highlight_spring: motion::spring_move(),
            draw_native_menus: true,
            key_text: self.text_muted,
            key_font_family: self.mono_font.clone(),
            key_text_size: px(11.),
            tooltip_radius: px(6.),
            tooltip_background: self.tooltip_bg,
            tooltip_border: self.tooltip_border,
            tooltip_padding_x: px(8.),
            tooltip_padding_y: px(4.),
            tooltip_text: self.tooltip_text,
            tooltip_text_size: px(11.5),
            tooltip_line_height: px(15.),
            tooltip_offset: px(6.),
            tooltip_enter: TOOLTIP_ENTER,
            tooltip_rise: px(3.),
        }
    }

    /// Build `gpui-component`'s [`ThemeConfig`] directly in Rust without any
    /// JSON serialization or `ThemeRegistry::load_themes_from_str` round-trip.
    pub(crate) fn to_component_theme_config(&self) -> ThemeConfig {
        let s = |color: Hsla| Some(SharedString::from(css(color)));

        let mut colors = ThemeConfigColors::default();
        colors.background = s(self.panel_bg);
        colors.foreground = s(self.text);
        colors.border = s(self.border);
        colors.window_border = s(self.border_strong);
        colors.ring = s(self.accent);
        colors.caret = s(self.accent);
        colors.selection = s(with_alpha(self.accent_border, 0x29));
        colors.accent = s(self.hover_bg);
        colors.accent_foreground = s(self.text);
        colors.muted = s(self.raised_bg);
        colors.muted_foreground = s(self.text_muted);
        colors.primary = s(self.primary);
        colors.primary_foreground = s(self.on_primary);
        colors.primary_hover = s(self.primary.opacity(0.9));
        colors.primary_active = s(self.primary.opacity(0.8));
        colors.secondary = s(self.raised_bg);
        colors.secondary_foreground = s(self.text);
        colors.secondary_hover = s(self.surface_hover);
        colors.secondary_active = s(self.surface_active);
        colors.danger = s(self.danger);
        colors.danger_foreground = s(self.on_danger);
        colors.warning = s(self.warning);
        colors.success = s(self.git_added);
        colors.info = s(self.link);
        colors.input = s(self.border_strong);
        colors.link = s(self.link);
        colors.link_hover = s(self.link);
        colors.link_active = s(self.link);
        colors.list = s(self.panel_bg);
        colors.list_active = s(self.surface_selected);
        colors.list_active_border = s(self.accent_border);
        colors.list_hover = s(self.surface_hover);
        colors.list_even = s(self.panel_bg);
        colors.list_head = s(self.panel_bg);
        colors.popover = s(self.raised_bg);
        colors.popover_foreground = s(self.text);
        colors.scrollbar = s(self.panel_bg.opacity(0.));
        colors.scrollbar_thumb = s(self.border_strong);
        colors.scrollbar_thumb_hover = s(self.text_muted);
        colors.tab = s(self.panel_bg.opacity(0.));
        colors.tab_foreground = s(self.text_secondary);
        colors.tab_active = s(self.surface_hover);
        colors.tab_active_foreground = s(self.text);
        colors.tab_bar = s(self.panel_bg);
        colors.title_bar = s(self.window_bg);
        colors.title_bar_border = s(self.window_bg);
        colors.drag_border = s(self.accent);
        colors.drop_target = s(self.accent_tint);
        colors.red = Some(css(self.terminal_ansi[1]));
        colors.green = Some(css(self.terminal_ansi[2]));
        colors.yellow = Some(css(self.terminal_ansi[3]));
        colors.blue = Some(css(self.terminal_ansi[4]));
        colors.magenta = Some(css(self.terminal_ansi[5]));
        colors.cyan = Some(css(self.terminal_ansi[6]));

        let status = StatusColors {
            created: Some(self.git_added),
            modified: Some(self.git_modified),
            deleted: Some(self.git_deleted),
            error: Some(self.danger),
            warning: Some(self.warning),
            info: Some(self.link),
            hint: Some(self.text_muted),
            success: Some(self.git_added),
            ..Default::default()
        };

        // Wire full theme-driven `dove_theme::SyntaxTheme` into `SyntaxColors`
        // (including `extra` scopes + font style, weight, background, underline, strikethrough).
        let syntax = syntax_colors_from_theme(&self.palette.syntax_theme);

        let mut highlight = HighlightThemeStyle::default();
        highlight.editor_background = Some(self.panel_bg.opacity(0.));
        highlight.editor_foreground = Some(self.text);
        highlight.editor_active_line = Some(self.accent.opacity(0.));
        highlight.editor_gutter_background = Some(self.panel_bg);
        highlight.editor_line_number = Some(self.line_number);
        highlight.editor_active_line_number = Some(self.text_secondary);
        highlight.editor_invisible = Some(self.line_number.opacity(0.5));
        highlight.status = status;
        highlight.syntax = syntax;

        let mut config = ThemeConfig::default();
        config.name = self.name.clone();
        config.mode = if self.dark { ComponentThemeMode::Dark } else { ComponentThemeMode::Light };
        config.font_family = Some(self.ui_font.clone());
        config.font_size = Some(f32::from(self.ui_size));
        config.mono_font_family = Some(self.mono_font.clone());
        config.mono_font_size = Some(f32::from(self.mono_size));
        config.radius = Some(f32::from(self.radius_control) as usize);
        config.radius_lg = Some(f32::from(self.radius_pane) as usize);
        config.window_radius = Some(12);
        config.shadow = Some(false);
        config.colors = colors;
        config.highlight = Some(highlight);
        config
    }
}

fn font_weight_to_content(weight: dove_types::FontWeight) -> FontWeightContent {
    let w = weight.0;
    if w < 150.0 {
        FontWeightContent::Thin
    } else if w < 250.0 {
        FontWeightContent::ExtraLight
    } else if w < 350.0 {
        FontWeightContent::Light
    } else if w < 450.0 {
        FontWeightContent::Normal
    } else if w < 550.0 {
        FontWeightContent::Medium
    } else if w < 650.0 {
        FontWeightContent::Semibold
    } else if w < 750.0 {
        FontWeightContent::Bold
    } else if w < 850.0 {
        FontWeightContent::ExtraBold
    } else {
        FontWeightContent::Black
    }
}

fn highlight_style_to_theme_style(style: DoveHighlightStyle) -> ThemeStyle {
    ThemeStyle {
        color: style.color.map(hsla_to_gpui),
        background_color: style.background_color.map(hsla_to_gpui),
        font_style: style.font_style.map(|fs| match fs {
            DoveFontStyle::Normal => HighlightFontStyle::Normal,
            DoveFontStyle::Italic => HighlightFontStyle::Italic,
            DoveFontStyle::Oblique => HighlightFontStyle::Oblique,
        }),
        font_weight: style.font_weight.map(font_weight_to_content),
        underline: style.underline.is_some(),
        underline_wavy: style.underline.is_some_and(|u| u.wavy),
        strikethrough: style.strikethrough,
    }
}

fn syntax_colors_from_theme(theme: &dove_theme::SyntaxTheme) -> SyntaxColors {
    let mut syntax = SyntaxColors::default();
    let resolve = |scope: &str| theme.style(scope).map(highlight_style_to_theme_style);

    syntax.attribute = resolve("attribute");
    syntax.boolean = resolve("boolean");
    syntax.comment = resolve("comment");
    syntax.comment_doc = resolve("comment.doc");
    syntax.constant = resolve("constant");
    syntax.constructor = resolve("constructor");
    syntax.embedded = resolve("embedded");
    syntax.emphasis = resolve("emphasis");
    syntax.emphasis_strong = resolve("emphasis.strong");
    syntax.enum_ = resolve("enum");
    syntax.function = resolve("function");
    syntax.hint = resolve("hint");
    syntax.keyword = resolve("keyword");
    syntax.label = resolve("label");
    syntax.link_text = resolve("link_text");
    syntax.link_uri = resolve("link_uri");
    syntax.number = resolve("number");
    syntax.operator = resolve("operator");
    syntax.predictive = resolve("predictive");
    syntax.preproc = resolve("preproc");
    syntax.primary = resolve("primary");
    syntax.property = resolve("property");
    syntax.punctuation = resolve("punctuation");
    syntax.punctuation_bracket = resolve("punctuation.bracket");
    syntax.punctuation_delimiter = resolve("punctuation.delimiter");
    syntax.punctuation_list_marker = resolve("punctuation.list_marker");
    syntax.punctuation_special = resolve("punctuation.special");
    syntax.string = resolve("string");
    syntax.string_escape = resolve("string.escape");
    syntax.string_regex = resolve("string.regex");
    syntax.string_special = resolve("string.special");
    syntax.string_special_symbol = resolve("string.special.symbol");
    syntax.tag = resolve("tag");
    syntax.tag_doctype = resolve("tag.doctype");
    syntax.text_code_span = resolve("text.code.span");
    syntax.text_literal = resolve("text.literal");
    syntax.title = resolve("title");
    syntax.type_ = resolve("type");
    syntax.variable = resolve("variable");
    syntax.variable_special = resolve("variable.special");
    syntax.variant = resolve("variant");

    // Populate every capture (including dotted sub-scopes like `function.method`,
    // `variable.parameter`, `type.builtin`, `keyword.control`) into `extra` so
    // longest dot-prefix fallback resolves every theme-defined scope cleanly.
    for (scope, style) in theme.iter() {
        syntax.extra.insert(scope.to_owned(), highlight_style_to_theme_style(style));
    }

    syntax
}

/// Convert GPUI [`WindowAppearance`] to GPUI-free [`Appearance`].
pub fn appearance_from_window(appearance: WindowAppearance) -> Appearance {
    match appearance {
        WindowAppearance::Light | WindowAppearance::VibrantLight => Appearance::Light,
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Appearance::Dark,
    }
}

/// Promote a deepened chromatic ink to a vivid fill/tint hue in OKLCH.
pub fn derive_vivid(color: Hsla) -> Hsla {
    hsla_to_gpui(dove_theme::derive_vivid(crate::types_compat::hsla_from_gpui(color)))
}

/// Pick a WCAG-safe (`>= 4.5:1`) foreground ink on top of `bg`.
pub fn on_color(bg: Hsla) -> Hsla {
    hsla_to_gpui(dove_theme::on_color(crate::types_compat::hsla_from_gpui(bg)))
}

/// `color` at the design's alpha byte, promoting deepened chromatic inks via OKLCH.
pub fn with_alpha(color: Hsla, alpha: u8) -> Hsla {
    hsla_to_gpui(dove_theme::with_alpha(crate::types_compat::hsla_from_gpui(color), alpha))
}

/// Accent swatch fill in Settings › Appearance as GPUI [`Hsla`].
pub fn accent_swatch(accent: Accent, dark: bool) -> Hsla {
    hsla_to_gpui(accent.swatch(if dark { Appearance::Dark } else { Appearance::Light }))
}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn hexa(value: u32) -> Hsla {
    rgba(value).into()
}

fn shadow(x: f32, y: f32, blur: f32, color: Hsla) -> BoxShadow {
    BoxShadow { color, offset: point(px(x), px(y)), blur_radius: px(blur), spread_radius: px(0.), inset: false }
}

/// `#rrggbbaa` for `ThemeConfigColors` string slots.
fn css(color: Hsla) -> String {
    let rgba = color.to_rgb();
    let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}{:02x}", channel(rgba.r), channel(rgba.g), channel(rgba.b), channel(rgba.a))
}

const TOOLTIP_DELAY: Duration = Duration::from_millis(350);
const TOOLTIP_GRACE: Duration = Duration::from_millis(250);
const TOOLTIP_ENTER: Duration = Duration::from_millis(120);

/// Process-wide shared theme registry so settings schema generation and the
/// background watcher share the same loaded theme catalog.
static SHARED_REGISTRY: LazyLock<Arc<Mutex<ThemeRegistry>>> = LazyLock::new(|| {
    let dir = dove_theme::user_themes_dir();
    let reg = ThemeRegistry::load(&dir);
    for diag in reg.diagnostics() {
        log::warn!("theme diagnostic ({:?}): {}", diag.path, diag.message);
    }
    Arc::new(Mutex::new(reg))
});

/// Snapshot of the currently loaded theme registry (built-ins + user themes).
pub fn registry_snapshot() -> ThemeRegistry {
    SHARED_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// All currently loaded themes in curated display order.
pub fn loaded_themes(_cx: &App) -> Vec<ThemeSpec> {
    let reg = SHARED_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    reg.list().into_iter().cloned().collect()
}

/// Look up a loaded theme by ID, display name, or legacy alias.
pub fn find_theme(id_or_name: &str) -> Option<ThemeSpec> {
    let reg = SHARED_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    reg.get(id_or_name).cloned()
}

/// Global GPUI state holding the active [`Tokens`].
struct ActiveTokens(Rc<Tokens>);
impl Global for ActiveTokens {}

/// Global GPUI state holding the theme manager, revision counter, and watcher.
struct ThemeRuntime {
    manager: ThemeManager,
    revision: u64,
    _watcher: Option<ThemeWatcher>,
}
impl Global for ThemeRuntime {}

fn ensure_runtime(cx: &mut App) {
    if !cx.has_global::<ThemeRuntime>() {
        let reg = registry_snapshot();
        let mut manager = ThemeManager::new(reg);
        manager.set_os_appearance(appearance_from_window(cx.window_appearance()));
        cx.set_global(ThemeRuntime { manager, revision: 0, _watcher: None });
    }
}

/// The tokens of the active theme.
pub fn tokens(cx: &App) -> Rc<Tokens> {
    cx.global::<ActiveTokens>().0.clone()
}

/// Pure default dark tokens for GPUI tests, without reading user settings.
#[cfg(test)]
pub fn init_for_test(cx: &mut App) {
    let reg = ThemeRegistry::with_builtins();
    let manager = ThemeManager::new(reg);
    cx.set_global(ThemeRuntime { manager, revision: 1, _watcher: None });
    cx.set_global(ActiveTokens(Rc::new(Tokens::dark())));
}

/// Key of the currently active (or previewed) theme.
pub fn active_theme(cx: &App) -> ThemeKey {
    cx.global::<ActiveTokens>().0.key.clone()
}

/// What Settings › Appearance changes on top of the resolved theme.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    accent: Accent,
    code_font: String,
    code_size: f32,
    line_height: f32,
    ligatures: bool,
    density: crate::kit::UiDensity,
    file_icons: bool,
    agent_labels: bool,
    color_blind_mode: bool,
}

impl Look {
    fn read() -> Self {
        use crate::settings::store::get;
        Self {
            accent: Accent::from_id(&get::<String>("appearance.accent", None)),
            code_font: get("appearance.code_font", None),
            code_size: get("appearance.code_size", None),
            line_height: get("appearance.line_height", None),
            ligatures: get("appearance.ligatures", None),
            density: crate::kit::UiDensity::from_id(&get::<String>("appearance.density", None)),
            file_icons: get("appearance.file_icons", None),
            agent_labels: get("appearance.agent_labels", None),
            color_blind_mode: get("appearance.color_blind_mode", None),
        }
    }

    fn prefs(&self) -> AppearancePrefs {
        AppearancePrefs {
            code_ligatures: self.ligatures,
            file_icons: self.file_icons,
            agent_labels: self.agent_labels,
            color_blind_mode: self.color_blind_mode,
        }
    }

    fn apply_to_spec(&self, spec: &mut ThemeSpec) {
        // Decoupled accent: never overwrites literal semantic `palette.blue`.
        spec.palette.apply_accent(self.accent, spec.key.appearance);
        if self.color_blind_mode {
            spec.palette.apply_color_blind_mode();
        }
        if !self.code_font.trim().is_empty() {
            spec.metrics.mono_font = self.code_font.trim().to_owned();
        }
        let size = if self.code_size.is_finite() && self.code_size > 0. { self.code_size.clamp(8., 32.) } else { 12.5 };
        let line_height = if self.line_height.is_finite() && self.line_height > 0. { self.line_height.clamp(1., 3.) } else { 1.6 };
        spec.metrics.mono_size = size;
        spec.metrics.line_number_size = size - 1.;
        spec.metrics.editor_line_height = (size * line_height).round();
        spec.metrics.compact = self.density == crate::kit::UiDensity::Compact;
    }
}

/// Persist `density` to `appearance.density` and rebuild tokens immediately.
pub fn set_density(density: crate::kit::UiDensity, cx: &mut App) {
    crate::settings::store::set(
        "appearance.density",
        &crate::settings::store::Scope::User,
        Some(Value::String(density.as_id().to_owned())),
        cx,
    );
}

/// Import a VS Code, Zed, or native Dove theme file into `<config>/dove/themes/`,
/// reload it into the live registry immediately, and activate the first imported
/// theme.
pub fn import_theme_from_path(src_path: &Path, cx: &mut App) -> anyhow::Result<Vec<ThemeKey>> {
    let themes_dir = dove_theme::user_themes_dir();
    let written = dove_theme::import_theme_file_to_dir(src_path, &themes_dir)?;
    let mut keys = Vec::new();
    {
        let mut reg = SHARED_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
        for path in &written {
            if let Ok(loaded) = reg.reload_user_file(path) {
                keys.extend(loaded);
            }
        }
    }
    if cx.has_global::<ThemeRuntime>() {
        *cx.global_mut::<ThemeRuntime>().manager.registry_mut() = registry_snapshot();
    }
    crate::pages::settings::json::provide_schema();
    if let Some(first) = keys.first() {
        select_theme_by_id(&first.id, cx);
    }
    Ok(keys)
}

/// Open a native file picker to import a VS Code or Zed `.json`/`.jsonc` theme
/// file into Dove and activate it immediately.
pub fn prompt_import_theme(window: &mut Window, cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Import VS Code or Zed theme (.json / .jsonc)".into()),
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = rx.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        cx.update(|cx| match import_theme_from_path(&path, cx) {
            Ok(keys) => {
                let names = keys.iter().map(|k| k.id.as_str()).collect::<Vec<_>>().join(", ");
                let msg = if names.is_empty() { "Theme imported.".to_owned() } else { format!("Imported and activated: {names}") };
                let _ = handle.update(cx, |_, window, cx| {
                    let note = Notification::new().with_type(NotificationType::Success).title("Theme imported").message(msg);
                    window.push_notification(note, cx);
                });
            }
            Err(err) => {
                let msg = format!("{err:#}");
                let _ = handle.update(cx, |_, window, cx| {
                    let note = Notification::new().with_type(NotificationType::Warning).title("Couldn't import theme").message(msg);
                    window.push_notification(note, cx);
                });
            }
        });
    })
    .detach();
}

/// Read `appearance.theme` (supporting both legacy flat strings and structured
/// `{ mode, dark, light }` objects, plus optional flat slot sub-settings).
pub fn read_selection(registry: &ThemeRegistry) -> ThemeSelection {
    let raw = crate::settings::store::get::<Value>("appearance.theme", None);
    let mut selection = registry.parse_selection(&raw);
    let raw_mode = crate::settings::store::get::<Value>("appearance.theme.mode", None);
    let raw_dark = crate::settings::store::get::<Value>("appearance.theme.dark", None);
    let raw_light = crate::settings::store::get::<Value>("appearance.theme.light", None);
    selection.apply_slot_overrides(raw_mode.as_str(), raw_dark.as_str(), raw_light.as_str());
    selection
}

/// Read user `appearance.theme_overrides` from `settings.jsonc`.
fn read_overrides() -> ThemeOverrides {
    let raw = crate::settings::store::get::<Value>("appearance.theme_overrides", None);
    match ThemeOverrides::from_value(&raw) {
        Ok(overrides) => overrides,
        Err(err) => {
            log::warn!("ignoring invalid appearance.theme_overrides: {err:#}");
            ThemeOverrides::default()
        }
    }
}

/// Current committed [`ThemeSelection`] (mode + dark/light slots).
pub fn selection(_cx: &App) -> ThemeSelection {
    let reg = SHARED_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    read_selection(&reg)
}

/// Persist a [`ThemeSelection`] to `appearance.theme` and apply it immediately.
pub fn set_selection(selection: ThemeSelection, cx: &mut App) {
    ensure_runtime(cx);
    cx.global_mut::<ThemeRuntime>().manager.cancel_preview();
    let value = selection.to_setting_value();
    crate::settings::store::set("appearance.theme", &crate::settings::store::Scope::User, Some(value), cx);
}

/// Select a specific theme by ID/name (updates its appearance's slot, locks
/// mode to that appearance, and preserves the opposite appearance slot).
pub fn select_theme_by_id(id_or_name: &str, cx: &mut App) {
    let Some(spec) = find_theme(id_or_name) else {
        return;
    };
    let mut sel = selection(cx);
    match spec.key.appearance {
        Appearance::Dark => {
            sel.mode = ThemeMode::Dark;
            sel.dark = spec.key.id;
        }
        Appearance::Light => {
            sel.mode = ThemeMode::Light;
            sel.light = spec.key.id;
        }
    }
    set_selection(sel, cx);
}

/// Set the theme used when dark appearance is active (e.g. in `system` mode).
pub fn set_dark_slot(id_or_name: &str, cx: &mut App) {
    let Some(spec) = find_theme(id_or_name) else {
        return;
    };
    let mut sel = selection(cx);
    sel.dark = spec.key.id;
    set_selection(sel, cx);
}

/// Set the theme used when light appearance is active (e.g. in `system` mode).
pub fn set_light_slot(id_or_name: &str, cx: &mut App) {
    let Some(spec) = find_theme(id_or_name) else {
        return;
    };
    let mut sel = selection(cx);
    sel.light = spec.key.id;
    set_selection(sel, cx);
}

/// What `appearance.theme` asks for as a 3-way mode: Dark, Light, or System.
pub use crate::first_run::theme_choice::ThemeChoice as ThemePreference;

/// Current 3-way theme mode (`Dark`, `Light`, or `System`).
pub fn preference(cx: &App) -> ThemePreference {
    match selection(cx).mode {
        ThemeMode::Dark => ThemePreference::Dark,
        ThemeMode::Light => ThemePreference::Light,
        ThemeMode::System => ThemePreference::System,
    }
}

/// Switch between Dark, Light, and System mode while preserving any custom
/// dark/light slot choices.
pub fn set_preference(preference: ThemePreference, cx: &mut App) {
    let mut sel = selection(cx);
    sel.mode = match preference {
        ThemePreference::Dark => ThemeMode::Dark,
        ThemePreference::Light => ThemeMode::Light,
        ThemePreference::System => ThemeMode::System,
    };
    set_selection(sel, cx);
}

/// Enter or clear a non-destructive live preview (used while hovering theme
/// cards in Settings or browsing `Theme:` commands in Ctrl+K).
pub fn set_preview(key: Option<ThemeKey>, cx: &mut App) {
    ensure_runtime(cx);
    let changed = {
        let rt = cx.global_mut::<ThemeRuntime>();
        let before = rt.manager.active_key();
        rt.manager.set_preview(key);
        rt.manager.active_key() != before
    };
    if changed {
        apply_current_from_runtime(cx);
    }
}

/// Enter live preview by theme ID or display name.
pub fn set_preview_by_id(id_or_name: &str, cx: &mut App) {
    let key = find_theme(id_or_name).map(|spec| spec.key);
    set_preview(key, cx);
}

/// Cancel any active live preview and restore the committed theme.
pub fn cancel_preview(cx: &mut App) {
    if !cx.has_global::<ThemeRuntime>() {
        return;
    }
    let was_previewing = cx.global_mut::<ThemeRuntime>().manager.cancel_preview();
    if was_previewing {
        apply_current_from_runtime(cx);
    }
}

/// Apply the stored theme preference and overrides (following OS appearance
/// when `mode` is `"system"`).
pub fn apply_preference(cx: &mut App) {
    ensure_runtime(cx);
    let os_appearance = appearance_from_window(cx.window_appearance());
    {
        let reg = registry_snapshot();
        let sel = read_selection(&reg);
        let overrides = read_overrides();
        let rt = cx.global_mut::<ThemeRuntime>();
        *rt.manager.registry_mut() = reg;
        rt.manager.set_os_appearance(os_appearance);
        rt.manager.set_selection(sel);
        rt.manager.set_overrides(overrides);
    }
    apply_current_from_runtime(cx);
}

/// Update OS appearance (called when Windows/macOS/Linux switches light/dark).
pub fn on_os_appearance_changed(appearance: WindowAppearance, cx: &mut App) {
    ensure_runtime(cx);
    let os_app = appearance_from_window(appearance);
    let should_apply = {
        let rt = cx.global_mut::<ThemeRuntime>();
        rt.manager.set_os_appearance(os_app);
        rt.manager.selection().mode == ThemeMode::System && !rt.manager.is_previewing()
    };
    if should_apply {
        apply_current_from_runtime(cx);
    }
}

/// Settings › Appearance changed the look (accent, code font, size, line
/// height, ligatures, density, icons, labels): rebuild tokens and component
/// theme directly in Rust.
pub fn apply_look(cx: &mut App) {
    ensure_runtime(cx);
    apply_current_from_runtime(cx);
}

/// Initialize Dove's theme subsystem and activate `initial` (used by GPUI tests).
#[cfg(test)]
pub fn init(initial: ThemeKey, cx: &mut App) {
    let reg = registry_snapshot();
    let os_app = appearance_from_window(cx.window_appearance());
    let mut manager = ThemeManager::new(reg);
    manager.set_os_appearance(os_app);
    manager.set_selection(match initial.appearance {
        Appearance::Dark => ThemeSelection::dark(initial.id.clone()),
        Appearance::Light => ThemeSelection::light(initial.id.clone()),
    });
    manager.set_overrides(read_overrides());
    cx.set_global(ThemeRuntime { manager, revision: 0, _watcher: None });
    TooltipDefaults::new().with_show_delay(TOOLTIP_DELAY).with_grace_period(TOOLTIP_GRACE).install(cx);
    apply_current_from_runtime(cx);
}

/// Initialize from stored user preferences (used at app startup).
pub fn init_from_settings(cx: &mut App) {
    let reg = registry_snapshot();
    let os_app = appearance_from_window(cx.window_appearance());
    let sel = read_selection(&reg);
    let overrides = read_overrides();
    let mut manager = ThemeManager::new(reg);
    manager.set_os_appearance(os_app);
    manager.set_selection(sel);
    manager.set_overrides(overrides);
    cx.set_global(ThemeRuntime { manager, revision: 0, _watcher: None });
    TooltipDefaults::new().with_show_delay(TOOLTIP_DELAY).with_grace_period(TOOLTIP_GRACE).install(cx);
    apply_current_from_runtime(cx);
}

/// Start watching `<config>/dove/themes/` for live hot-reload.
///
/// Valid edits apply immediately; invalid JSON/validation errors keep the
/// previous valid theme active and show a non-destructive warning toast.
pub fn start_watcher(cx: &mut App) {
    ensure_runtime(cx);
    if cx.global::<ThemeRuntime>()._watcher.is_some() {
        return;
    }

    let dir = dove_theme::user_themes_dir();
    let (tx, rx) = smol::channel::unbounded::<ThemeReloadEvent>();
    let watcher = match ThemeWatcher::start(dir, SHARED_REGISTRY.clone(), move |event| {
        let _ = tx.try_send(event);
    }) {
        Ok(w) => w,
        Err(err) => {
            log::warn!("could not start theme watcher: {err:#}");
            return;
        }
    };
    cx.global_mut::<ThemeRuntime>()._watcher = Some(watcher);

    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| handle_reload_event(event, cx));
        }
    })
    .detach();
}

fn handle_reload_event(event: ThemeReloadEvent, cx: &mut App) {
    match event {
        ThemeReloadEvent::Updated { .. } => {
            let reg = registry_snapshot();
            if cx.has_global::<ThemeRuntime>() {
                *cx.global_mut::<ThemeRuntime>().manager.registry_mut() = reg;
                apply_current_from_runtime(cx);
            }
            // Refresh settings & theme JSON schemas so newly added/removed themes appear in autocomplete.
            crate::pages::settings::json::provide_schema();
        }
        ThemeReloadEvent::Error { path, message } => {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("theme file");
            log::warn!("theme hot-reload skipped for {} (keeping active theme): {message}", path.display());
            let title = format!("Couldn't reload theme {name}");
            let body = format!("{message}. Keeping the previous valid theme active.");
            for handle in cx.windows() {
                let (title, body) = (title.clone(), body.clone());
                let _ = handle.update(cx, |_, window, cx| {
                    let note = Notification::new().with_type(NotificationType::Warning).title(title).message(body);
                    window.push_notification(note, cx);
                });
            }
        }
    }
}

fn apply_current_from_runtime(cx: &mut App) {
    let (mut spec, revision) = {
        let rt = cx.global_mut::<ThemeRuntime>();
        rt.revision = rt.revision.wrapping_add(1);
        (rt.manager.active_theme(), rt.revision)
    };
    let look = Look::read();
    look.apply_to_spec(&mut spec);
    let mut tokens = Tokens::from_spec(&spec, look.prefs(), revision);
    tokens.density = look.density;
    let tokens = Rc::new(tokens);
    install_tokens(tokens, cx);
}

fn install_tokens(tokens: Rc<Tokens>, cx: &mut App) {
    let is_light = !tokens.dark;
    cx.set_global(ActiveTokens(tokens.clone()));
    let lean = crate::lean::is_on(cx);
    let config = Rc::new(tokens.to_component_theme_config());
    Theme::update(cx, |theme| {
        theme.apply_config(&config);
        theme.font_family = tokens.ui_font.clone();
        theme.mono_font_family = tokens.mono_font.clone();
        theme.font_size = tokens.ui_size;
        theme.mono_font_size = tokens.mono_size;
        theme.radius = tokens.radius_control;
        theme.radius_lg = tokens.radius_pane;
        theme.window_radius = px(12.);
        theme.shadow = false;
        if !lean {
            theme.cursor_blink = gpui_kit::base::input::CursorBlink::default().with_idle_timeout(Duration::from_secs(10));
        }
    });
    tokens.popup_style().install(cx);
    crate::panes::file::install_completion_look(&tokens, cx);
    crate::win_icon::set_light(is_light);
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn rgba_hex(color: Hsla) -> u32 {
        let rgba = color.to_rgb();
        let channel = |v: f32| u32::from((v.clamp(0., 1.) * 255.).round() as u8);
        (channel(rgba.r) << 24) | (channel(rgba.g) << 16) | (channel(rgba.b) << 8) | channel(rgba.a)
    }

    #[test]
    fn oklab_derive_vivid_lifts_light_inks_and_preserves_dark_and_greys() {
        let light = Tokens::light();
        let dark = Tokens::dark();
        for ink in [light.red, light.yellow, light.green, light.blue, light.pink, light.teal, light.indigo, light.purple, light.orange] {
            let lifted = derive_vivid(ink);
            assert!(lifted.l >= ink.l, "expected light ink to lift in lightness");
            assert_eq!(rgba_hex(with_alpha(ink, 0x14)) & 0xff, 0x14);
        }
        for color in [dark.blue, dark.pink, dark.text, dark.panel_bg, hex(0x000000), hex(0xffffff)] {
            assert_eq!(rgba_hex(derive_vivid(color)), rgba_hex(color));
        }
    }

    #[test]
    fn surface_step_scales_monotonically_in_oklab_on_dark_and_light() {
        for tokens in [Tokens::dark(), Tokens::light()] {
            let s0 = tokens.surface_step(0.0);
            let s1 = tokens.surface_step(0.05);
            let s2 = tokens.surface_step(0.12);
            let s3 = tokens.surface_step(0.20);
            assert_eq!(s0.a, 0.0);
            assert!(s1.a > 0.0 && s1.a < s2.a && s2.a < s3.a, "expected monotonic alpha: {}, {}, {}", s1.a, s2.a, s3.a);
        }
    }

    #[test]
    fn popup_style_tooltip_is_theme_aware_with_wcag_contrast() {
        let dark = Tokens::dark();
        let light_spec = dove_theme::parse_theme_str(
            r##"{ "name": "Pale Tooltip", "appearance": "light", "colors": { "tooltip_bg": "#f5f5f7" } }"##,
            dove_theme::ThemeSource::BuiltIn,
        )
        .unwrap();
        let light_tt = Tokens::from_spec(&light_spec[0], AppearancePrefs::default(), 1);
        for tok in [&dark, &light_tt] {
            let ps = tok.popup_style();
            let bg = crate::types_compat::hsla_from_gpui(ps.tooltip_background).to_rgba();
            let fg = crate::types_compat::hsla_from_gpui(ps.tooltip_text).to_rgba();
            assert!(bg.contrast_ratio(fg) >= 4.5, "tooltip contrast too low: {}", bg.contrast_ratio(fg));
        }
    }

    #[test]
    fn direct_component_theme_config_populates_colors_and_full_syntax_scopes() {
        let dark = Tokens::dark();
        let cfg = dark.to_component_theme_config();
        assert_eq!(cfg.name.as_ref(), "Dark");
        assert!(cfg.mode.is_dark());
        assert_eq!(cfg.colors.background.as_deref(), Some("#232326ff"));
        assert_eq!(cfg.colors.foreground.as_deref(), Some("#ececf1ff"));
        assert_eq!(cfg.colors.ring.as_deref(), Some("#409cffff"));
        assert_eq!(cfg.colors.red.as_deref(), Some("#ff453aff"));
        let hl = cfg.highlight.as_ref().expect("highlight populated");
        assert_eq!(hl.editor_gutter_background, Some(dark.panel_bg));
        assert_eq!(hl.syntax.keyword.and_then(|s| s.color), Some(dark.syntax.keyword));
        assert_eq!(hl.status.created, Some(dark.git_added));
        // Longest dot-prefix fallback through gpui-component `SyntaxColors::style`.
        let fn_method = hl.syntax.style("function.method").expect("function.method style");
        let fn_method_call = hl.syntax.style("function.method.call").expect("function.method.call fallback");
        assert_eq!(fn_method_call.color, fn_method.color);
        assert!(hl.syntax.style("comment.doc").and_then(|s| s.font_style).is_some());
    }

    #[test]
    fn no_legacy_light_inks_vivid_or_hardcoded_ui_color_bypasses() {
        fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }

        let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        collect_rs(&crate_root.join("src"), &mut files);
        collect_rs(&crate_root.join("../dove-theme/src"), &mut files);

        let forbidden_legacy = ["LIGHT_INKS", "light_veil(", "theme::vivid(", "dove_theme::vivid("];
        let mut legacy_hits = Vec::new();
        let mut bypass_hits = Vec::new();

        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else { continue };
            let rel = file.strip_prefix(crate_root).unwrap_or(&file).to_string_lossy().replace('\\', "/");
            let is_theme_rs = rel == "src/theme.rs";
            let is_dove_src = file.starts_with(crate_root.join("src"));

            let mut in_test_mod = false;
            for (idx, line) in text.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("#[cfg(test)]") {
                    in_test_mod = true;
                }
                if in_test_mod {
                    continue;
                }
                if trimmed.starts_with("//") {
                    continue;
                }
                for pat in forbidden_legacy {
                    if line.contains(pat) {
                        legacy_hits.push(format!("{rel}:{}: {trimmed}", idx + 1));
                    }
                }
                if is_dove_src && !is_theme_rs {
                    let has_word_call = |haystack: &str, needle: &str| {
                        haystack.match_indices(needle).any(|(pos, _)| {
                            let prev_ok = pos == 0
                                || (!haystack.as_bytes()[pos - 1].is_ascii_alphanumeric()
                                    && haystack.as_bytes()[pos - 1] != b'_'
                                    && haystack.as_bytes()[pos - 1] != b'.');
                            prev_ok && !haystack[..pos].trim_end().ends_with("fn")
                        })
                    };
                    for pat in ["white()", "black()", "rgb(0x", "rgba(0x", "hsla("] {
                        if has_word_call(line, pat) {
                            bypass_hits.push(format!("{rel}:{}: {trimmed}", idx + 1));
                        }
                    }
                }
            }
        }

        assert!(legacy_hits.is_empty(), "legacy LIGHT_INKS/vivid/light_veil found:\n{}", legacy_hits.join("\n"));
        assert!(bypass_hits.is_empty(), "hardcoded UI color bypasses found:\n{}", bypass_hits.join("\n"));
    }

    #[test]
    fn read_selection_reads_registered_settings_without_panic() {
        let reg = ThemeRegistry::with_builtins();
        let selection = read_selection(&reg);
        assert!(!selection.dark.is_empty());
        assert!(!selection.light.is_empty());
    }
}
