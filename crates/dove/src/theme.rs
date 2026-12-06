//! Every design token dove draws with: colours, radii, spacing and fonts.
//!
//! Views never name a colour or a size directly; they read [`Tokens`] through
//! [`tokens`]. The gpui-component theme (buttons, inputs, lists, the dock skin,
//! the editor's syntax colours) and the terminal palette are both derived from
//! the same tokens, so a redesign is a matter of editing this file.

use std::{path::Path, rc::Rc, time::Duration};

use crate::{motion, settings::Material};

use gpui_kit::assets::IconName;

use dove_terminal::{TerminalPalette, TerminalStyle};
use gpui_kit::component::{Theme, ThemeRegistry, popup_style::PopupStyle, tooltip::TooltipDefaults};
use gpui_kit::*;
use serde_json::{Value, json};

/// The themes dove ships.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeId {
    /// Warm charcoal, the default.
    #[default]
    Dusk,
    /// Warm light.
    Ivory,
}

impl ThemeId {
    pub const ALL: [ThemeId; 2] = [ThemeId::Dusk, ThemeId::Ivory];

    pub fn name(self) -> &'static str {
        match self {
            ThemeId::Dusk => "Dusk",
            ThemeId::Ivory => "Ivory",
        }
    }

    /// The theme with this name. Names stored by earlier versions
    /// ("Dove Dark", "Dove Light") map to their successors.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Dusk" | "Dove Dark" => Some(ThemeId::Dusk),
            "Ivory" | "Dove Light" => Some(ThemeId::Ivory),
            _ => None,
        }
    }

    fn tokens(self) -> Tokens {
        match self {
            ThemeId::Dusk => Tokens::dusk(),
            ThemeId::Ivory => Tokens::ivory(),
        }
    }
}

/// Syntax colours for the editor and markdown code blocks.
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

/// The profiler's flame graph bars (frame 12720).
#[derive(Clone, Debug)]
pub struct FlameTokens {
    /// The root, runtimes, the OS and system libraries.
    pub system: Hsla,
    /// The function with the most self time.
    pub hot: Hsla,
    /// Everything else, by package or module: teal, clay, amber, green, brown.
    pub palette: [Hsla; 5],
    /// Labels on the bars.
    pub text: Hsla,
}

/// Flock flows' node editor and live view (design/app/flock-flow-*.png):
/// the canvas, node cards, the wire kinds and the run states.
#[derive(Clone, Debug)]
pub struct FlowTokens {
    /// The canvas under the grid.
    pub canvas_bg: Hsla,
    /// The editor's title bar, palette and inspector.
    pub chrome_bg: Hsla,
    /// Grid lines every 24px, and every fifth one.
    pub grid_minor: Hsla,
    pub grid_major: Hsla,
    pub node_bg: Hsla,
    pub node_border: Hsla,
    pub node_shadow: BoxShadow,
    /// A node card's mono model chip.
    pub chip_bg: Hsla,
    /// Header tints per palette group: agents (clay), flow control
    /// (violet), tools (slate), triggers (moss), output (amber).
    pub head_agent: Hsla,
    pub head_control: Hsla,
    pub head_tool: Hsla,
    pub head_trigger: Hsla,
    pub head_output: Hsla,
    /// The palette group's glyph colour; its tile is the matching `head_*`.
    pub icon_control: Hsla,
    pub icon_tool: Hsla,
    pub icon_trigger: Hsla,
    pub icon_output: Hsla,
    /// Wires: runs next (cream), hands work to (clay), results (blue), can
    /// talk (violet, dashed).
    pub exec: Hsla,
    pub delegate: Hsla,
    pub data: Hsla,
    pub talk: Hsla,
    /// Inside a ring port.
    pub port_fill: Hsla,
    /// The selected node's or wire's ring.
    pub selection: Hsla,
    pub marquee_fill: Hsla,
    /// Wire label pills.
    pub pill_bg: Hsla,
    pub pill_border: Hsla,
    /// The copies badge in a header ("● ×3").
    pub badge_bg: Hsla,
    // Run states: rings and chips.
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
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default();
        let ext = |candidates: &[&str]| {
            candidates
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        };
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

/// The design tokens of one theme.
#[derive(Clone, Debug)]
pub struct Tokens {
    pub id: ThemeId,
    pub dark: bool,

    // Surfaces.
    /// The window behind every pane (translucent: the desktop shows through
    /// when the material is Glass or Clear).
    pub window_bg: Hsla,
    /// A pane's body.
    pub panel_bg: Hsla,
    /// Raised controls inside a pane: inputs, chips, the active segment.
    pub raised_bg: Hsla,
    /// Hovered rows and the active tab.
    pub hover_bg: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    /// Floating glass surfaces: the flight bar, sheets, popovers.
    pub glass_bg: Hsla,
    /// The hairline around glass surfaces.
    pub glass_border: Hsla,
    /// Drop shadow colour of floating surfaces.
    pub shadow: Hsla,
    /// The dimming layer behind sheets and the nest overview.
    pub scrim: Hsla,
    /// Popovers and drawers (path popover, dock menu, files drawer).
    pub popover_bg: Hsla,
    /// The settings sheet's body.
    pub sheet_bg: Hsla,
    /// Backdrop blur (CSS `blur()` radius) under [`Tokens::glass_bg`]: the
    /// flight bar, the flight sheet and the nest hint bar. Zero (no blur is
    /// drawn at all) for the Solid material.
    pub glass_blur: Pixels,
    /// Backdrop blur under [`Tokens::popover_bg`]: popovers and the dock menu.
    pub popover_blur: Pixels,
    /// Backdrop blur under [`Tokens::sheet_bg`]: the settings sheet.
    pub sheet_blur: Pixels,
    /// Backdrop blur of the workspace behind the settings and nest scrims.
    pub scrim_blur: Pixels,
    /// Floating dock bar: `0 14 36` in [`Tokens::shadow`].
    pub bar_shadow: BoxShadow,
    /// Popovers and drawers: a soft drop plus a 1px ring.
    pub popover_shadow: BoxShadow,
    pub popover_ring: BoxShadow,
    /// Sheets: `0 30 70`.
    pub sheet_shadow: BoxShadow,
    /// Glow around the focused pane: `0 6 24` in the accent.
    pub pane_focus_shadow: BoxShadow,
    /// Nest overview cards: `0 6 16`.
    pub nest_card_shadow: BoxShadow,
    /// The dock's agent stack pill (`dock-agents`): its fill, the ring
    /// around each logo, and its drop (none in Dusk).
    pub agent_stack_bg: Hsla,
    pub agent_stack_ring: Hsla,
    pub agent_stack_shadow: BoxShadow,

    // Ink.
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub line_number: Hsla,

    // Accent.
    /// Focus rings, the caret and the focused pane's stroke (clay).
    pub accent: Hsla,
    /// Tint for selected rows.
    pub accent_tint: Hsla,
    /// Border of selected rows.
    pub accent_border: Hsla,
    pub link: Hsla,
    /// Filled primary buttons, and the text on them.
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub danger: Hsla,
    pub warning: Hsla,

    // Agent / task status.
    pub status_done: Hsla,
    /// Cards sunk into a pane's body: an agent's tool, plan and task cards.
    pub well_bg: Hsla,
    /// Small counters in a pane header (an agent's context and cost).
    pub pill_bg: Hsla,

    // Git.
    pub git_added: Hsla,
    pub git_modified: Hsla,
    pub git_deleted: Hsla,
    pub git_conflict: Hsla,

    /// Brand colours of file-type icons.
    pub filetype: FileTypeColors,

    pub syntax: SyntaxTokens,
    /// The profiler's flame graph.
    pub flame: FlameTokens,
    /// Flock flows' editor and live view.
    pub flow: FlowTokens,

    // Terminal.
    pub terminal_ansi: [Hsla; 16],
    pub terminal_selection: Hsla,

    // Shape.
    pub radius_window: Pixels,
    pub radius_pane: Pixels,
    pub radius_control: Pixels,
    /// Sheets (settings, flight sheet).
    pub radius_sheet: Pixels,
    /// The floating dock bar.
    pub radius_bar: Pixels,
    /// Space between neighbouring panes.
    pub pane_gap: Pixels,
    pub pane_header_height: Pixels,
    /// Thickness of the active tab's underline.
    pub tab_underline: Pixels,
    pub top_strip_height: Pixels,
    pub dock_bar_height: Pixels,
    pub dock_bar_width: Pixels,
    /// Distance from the window's bottom edge to the dock bar.
    pub dock_bar_bottom: Pixels,
    pub sheet_width: Pixels,
    pub sheet_max_height: Pixels,
    /// Popovers, the files drawer, nest cards and the hint bar.
    pub radius_popover: Pixels,
    /// Stroke of the focused pane (accent_border colour).
    pub pane_focus_border: Pixels,
    /// Stroke of the selected nest card (accent colour).
    pub nest_card_border: Pixels,
    pub popover_width: Pixels,
    pub nest_card_width: Pixels,
    pub nest_card_height: Pixels,
    pub hint_bar_height: Pixels,
    pub settings_sheet_width: Pixels,
    pub settings_sheet_height: Pixels,
    /// The docks' design sizes (a 1440 × 900 frame), the largest a dock
    /// takes on its own: smaller windows give it a share of their width
    /// (height, for the bottom dock) down to its minimum below
    /// (crate::workspace's `DockRule`).
    pub left_dock_width: Pixels,
    pub right_dock_width: Pixels,
    pub bottom_dock_height: Pixels,
    pub left_dock_min_width: Pixels,
    pub right_dock_min_width: Pixels,
    pub bottom_dock_min_height: Pixels,
    /// The widest a transcript's text runs (the watch view's agent block):
    /// past it the column centres, so lines stay readable on a wide window.
    pub reading_width: Pixels,

    // Brand images (asset paths) for this theme's background.
    pub brand_mark: &'static str,
    pub brand_logo: &'static str,
    /// Flock's logo (three doves in a V): cream doves on a clay tile, the
    /// same in every theme, like the brand mark.
    pub flock_tile: Hsla,
    pub flock_mark: Hsla,

    // Type.
    pub ui_font: SharedString,
    pub mono_font: SharedString,
    pub ui_size: Pixels,
    pub row_size: Pixels,
    pub status_size: Pixels,
    pub mono_size: Pixels,
    /// Row height of the code editor (21px rows at the 12.5px mono size).
    pub editor_line_height: Pixels,
    /// The code editor's line numbers, a touch smaller than the code.
    pub line_number_size: Pixels,
    pub chip_size: Pixels,
    pub terminal_line_height: f32,
    /// Project avatar tiles (the top strip's project pills, the Projects
    /// sheet, All projects): the same eight hues in every theme.
    pub avatars: [Hsla; 8],

    // Controls of a view's toolbars (the watch view's): its ghost buttons,
    // toggles and segmented controls share one height, icon and label size
    // (and [`Tokens::radius_control`]), so they line up and can't drift.
    pub control_height: Pixels,
    pub control_icon_size: Pixels,
    pub control_text_size: Pixels,
    /// The one header row of a view with columns (the watch view's): each
    /// column's header lines up in it.
    pub view_header_height: Pixels,
}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn hexa(value: u32) -> Hsla {
    rgba(value).into()
}

/// `#rrggbb` at `alpha` (0..=1).
fn hex_alpha(value: u32, alpha: f32) -> Hsla {
    hex(value).opacity(alpha)
}

/// A drop shadow `x y blur` in `color`, as the design's CSS writes them.
fn shadow(x: f32, y: f32, blur: f32, color: Hsla) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(x), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// A 1px ring around a surface (`0 0 0 1px`).
fn ring(color: Hsla) -> BoxShadow {
    BoxShadow {
        spread_radius: px(1.),
        ..shadow(0., 0., 0., color)
    }
}

impl Tokens {
    /// Shadows for popovers and drawers: the drop and the ring.
    pub fn popover_shadows(&self) -> Vec<BoxShadow> {
        vec![self.popover_shadow.clone(), self.popover_ring.clone()]
    }

    /// Shadows for sheets.
    pub fn sheet_shadows(&self) -> Vec<BoxShadow> {
        vec![self.sheet_shadow.clone()]
    }
}

/// Fonts bundled with dove (see `assets/fonts`), so the UI looks the same
/// whether or not they are installed.
pub const UI_FONT: &str = "Inter";
pub const MONO_FONT: &str = "JetBrains Mono";

// Backdrop blurs of the glass surfaces: the design CSS's `backdrop-filter:
// blur()` radii (design/code/*.html), which are standard deviations in CSS
// pixels, as `Styled::backdrop_blur` takes them.
/// The flight bar (`blur(15px)`), also the flight sheet (18) and hint bar (12).
const GLASS_BLUR: Pixels = px(15.);
/// The path popover, dock menu and files drawer: `blur(15px)`.
const POPOVER_BLUR: Pixels = px(15.);
/// The settings sheet: `blur(20px)`.
const SHEET_BLUR: Pixels = px(20.);
/// The settings and nest scrims; the design has no figure, so the sheet's.
const SCRIM_BLUR: Pixels = px(20.);

/// How long the pointer rests on something before its tooltip shows.
const TOOLTIP_DELAY: Duration = Duration::from_millis(350);
/// How long a tooltip stays after the pointer leaves, during which the next
/// one shows without the delay.
const TOOLTIP_GRACE: Duration = Duration::from_millis(250);
/// A tooltip's fade and rise.
const TOOLTIP_ENTER: Duration = Duration::from_millis(120);

impl Tokens {
    pub fn dusk() -> Self {
        let accent = hex(0xd98063);
        let warning = hex(0xddb25f);
        let git_added = hex(0x93ba84);
        let danger = hex(0xe07a6a);
        Self {
            id: ThemeId::Dusk,
            dark: true,
            window_bg: hex_alpha(0x1a1816, 0.85),
            panel_bg: hex_alpha(0x221f1b, 0.88),
            raised_bg: hex(0x2b2823),
            hover_bg: hex(0x332f29),
            border: hexa(0xffffff12),
            border_strong: hexa(0xffffff21),
            // The design's glass: 70% (bar, flight sheet), 88% (popovers),
            // 91% (settings sheet), over a backdrop blur. Where no blur is
            // drawn `tokens_for` raises these to near-opaque.
            glass_bg: hex_alpha(0x26231f, 0.70),
            glass_border: hexa(0xffffff1c),
            shadow: hexa(0x00000080),
            scrim: hexa(0x0a090866),
            popover_bg: hex_alpha(0x2a2722, 0.88),
            sheet_bg: hex_alpha(0x26231f, 0.91),
            glass_blur: GLASS_BLUR,
            popover_blur: POPOVER_BLUR,
            sheet_blur: SHEET_BLUR,
            scrim_blur: SCRIM_BLUR,
            bar_shadow: shadow(0., 14., 36., hexa(0x00000080)),
            popover_shadow: shadow(0., 16., 40., hexa(0x00000099)),
            popover_ring: ring(hexa(0x0000004d)),
            sheet_shadow: shadow(0., 30., 70., hexa(0x000000a0)),
            pane_focus_shadow: shadow(0., 6., 24., hexa(0xd9806330)),
            nest_card_shadow: shadow(0., 6., 16., hexa(0x00000044)),
            agent_stack_bg: hexa(0xffffff0d),
            agent_stack_ring: hex(0x2e2b26),
            agent_stack_shadow: shadow(0., 0., 0., hexa(0x00000000)),
            text: hex(0xf2ebdd),
            text_secondary: hex(0xbdb4a5),
            text_muted: hex(0x857c6f),
            line_number: hex(0x5a534a),
            accent,
            accent_tint: hexa(0xd980632b),
            accent_border: hexa(0xd98063b3),
            link: hex(0x9db8d6),
            primary: accent,
            on_primary: hex(0x1a1816),
            danger,
            warning,
            status_done: git_added,
            well_bg: hexa(0x00000026),
            pill_bg: hexa(0xffffff0d),
            git_added,
            git_modified: warning,
            git_deleted: danger,
            git_conflict: hex(0xc99ab8),
            filetype: FileTypeColors {
                rust: hex(0xdea584),
                toml: hex(0xc9a27e),
                markdown: hex(0x7faed6),
                git: hex(0xe8836a),
                c: hex(0xa8b9cc),
                cpp: hex(0x6fa8dc),
                go: hex(0x5dc9e2),
                cmake: hex(0x7fa7d9),
                python: hex(0x7ea9d6),
                typescript: hex(0x6fa3e0),
                zig: hex(0xe3a64e),
            },
            syntax: SyntaxTokens {
                keyword: hex(0xe0907a),
                number: hex(0xe6a96a),
                string: hex(0xbacb8e),
                comment: hex(0x70685d),
                type_: hex(0x9cc4b9),
                function: hex(0xe9cf9c),
                constant: hex(0xe6a96a),
                punctuation: hex(0x9a9083),
                tag: hex(0xe0907a),
                attribute: hex(0x9cc4b9),
                title: hex(0xf2ebdd),
            },
            flame: FlameTokens {
                system: hex(0x6f675c),
                hot: hex(0xe07a5a),
                palette: [hex(0x5e8f8a), hex(0xc2674a), hex(0xb8934a), hex(0x7e9a6e), hex(0x9b7a4a)],
                text: hex(0x1a1816),
            },
            flow: FlowTokens {
                canvas_bg: hex(0x1a1816),
                chrome_bg: hex(0x1e1b18),
                grid_minor: hexa(0xffffff07),
                grid_major: hexa(0xffffff0e),
                node_bg: hex(0x262320),
                node_border: hex(0x3d3935),
                node_shadow: shadow(0., 6., 18., hexa(0x00000066)),
                chip_bg: hex(0x2f2c29),
                head_agent: hex(0x41312b),
                head_control: hex(0x3c353d),
                head_tool: hex(0x353a41),
                head_trigger: hex(0x373a30),
                head_output: hex(0x42392a),
                icon_control: hex(0xb39ddb),
                icon_tool: hex(0x8fb3e0),
                icon_trigger: git_added,
                icon_output: warning,
                exec: hex(0xf2ebdd),
                delegate: accent,
                data: hex(0x8fb3e0),
                talk: hex(0xb39ddb),
                port_fill: hex(0x1a1816),
                selection: accent,
                marquee_fill: hexa(0xd980631a),
                pill_bg: hex(0x2b2823),
                pill_border: hexa(0xffffff21),
                badge_bg: hex(0x5f4237),
                running: accent,
                done: git_added,
                failed: danger,
                queued: hex(0x857c6f),
            },
            terminal_ansi: [
                hex(0x2b2823),
                hex(0xe07a6a),
                hex(0x93ba84),
                hex(0xddb25f),
                hex(0x9db8d6),
                hex(0xc99ab8),
                hex(0x8fc0b4),
                hex(0xbdb4a5),
                hex(0x5a534a),
                hex(0xee9585),
                hex(0xaacb9b),
                hex(0xe9c77e),
                hex(0xb6cbe2),
                hex(0xd9b0cb),
                hex(0xa8d2c8),
                hex(0xf2ebdd),
            ],
            terminal_selection: hexa(0xd980634d),
            radius_window: px(14.),
            radius_pane: px(12.),
            radius_control: px(8.),
            radius_sheet: px(20.),
            radius_bar: px(18.),
            pane_gap: px(8.),
            pane_header_height: px(40.),
            tab_underline: px(2.),
            top_strip_height: px(40.),
            dock_bar_height: px(56.),
            dock_bar_width: px(840.),
            dock_bar_bottom: px(18.),
            sheet_width: px(840.),
            sheet_max_height: px(484.),
            radius_popover: px(14.),
            pane_focus_border: px(1.5),
            nest_card_border: px(2.),
            popover_width: px(330.),
            nest_card_width: px(310.),
            nest_card_height: px(296.),
            hint_bar_height: px(44.),
            settings_sheet_width: px(1040.),
            settings_sheet_height: px(740.),
            left_dock_width: px(256.),
            right_dock_width: px(400.),
            bottom_dock_height: px(300.),
            left_dock_min_width: px(200.),
            right_dock_min_width: px(280.),
            bottom_dock_min_height: px(160.),
            reading_width: px(720.),
            brand_mark: "brand/dove-mark-cream.png",
            brand_logo: "brand/dove-logo-cream.png",
            flock_tile: hex(0xd98063),
            flock_mark: hex(0xf5f0e6),
            ui_font: UI_FONT.into(),
            mono_font: MONO_FONT.into(),
            ui_size: px(13.),
            row_size: px(12.5),
            status_size: px(11.5),
            mono_size: px(12.5),
            editor_line_height: px(21.),
            line_number_size: px(12.),
            chip_size: px(11.),
            terminal_line_height: 1.6,
            avatars: [
                hex(0xb85c3e),
                hex(0x3f7a6e),
                hex(0x6b5a8e),
                hex(0xa57a22),
                hex(0x4f7ca8),
                hex(0x5e564b),
                hex(0x7e9a7a),
                hex(0xb4483a),
            ],
            control_height: px(26.),
            control_icon_size: px(14.),
            control_text_size: px(12.),
            view_header_height: px(44.),
        }
    }

    pub fn ivory() -> Self {
        let accent = hex(0xb85c3e);
        let warning = hex(0xa57a22);
        let git_added = hex(0x5e8a52);
        let danger = hex(0xb4483a);
        Self {
            id: ThemeId::Ivory,
            dark: false,
            window_bg: hex_alpha(0xf7f2e9, 0.83),
            panel_bg: hex_alpha(0xfffdf9, 0.91),
            raised_bg: hex(0xf1eadd),
            hover_bg: hex(0xece4d5),
            border: hexa(0x2a221814),
            border_strong: hexa(0x2a221824),
            // The design's glass, as in Dusk.
            glass_bg: hex_alpha(0xfffdf9, 0.70),
            glass_border: hexa(0xffffffcc),
            shadow: hexa(0x5a402833),
            scrim: hexa(0xf7f2e959),
            popover_bg: hex_alpha(0xfffdf9, 0.88),
            sheet_bg: hex_alpha(0xfbf8f2, 0.91),
            glass_blur: GLASS_BLUR,
            popover_blur: POPOVER_BLUR,
            sheet_blur: SHEET_BLUR,
            scrim_blur: SCRIM_BLUR,
            bar_shadow: shadow(0., 14., 36., hexa(0x5a402833)),
            popover_shadow: shadow(0., 16., 40., hexa(0x5a40283d)),
            popover_ring: ring(hexa(0x2a22181a)),
            sheet_shadow: shadow(0., 30., 70., hexa(0x5a402840)),
            pane_focus_shadow: shadow(0., 6., 24., hexa(0xb85c3e30)),
            nest_card_shadow: shadow(0., 6., 16., hexa(0x5a402833)),
            agent_stack_bg: hex_alpha(0xfffdf9, 0.91),
            agent_stack_ring: hex(0xfffdf9),
            agent_stack_shadow: shadow(0., 2., 6., hexa(0x00000022)),
            text: hex(0x1f1b16),
            text_secondary: hex(0x5e564b),
            text_muted: hex(0x968c7d),
            line_number: hex(0xc3b9a8),
            accent,
            accent_tint: hexa(0xb85c3e1f),
            accent_border: hexa(0xb85c3eb3),
            link: hex(0x4f7ca8),
            primary: accent,
            on_primary: hex(0xfffdf9),
            danger,
            warning,
            status_done: git_added,
            well_bg: hex_alpha(0xf1eadd, 0.5),
            pill_bg: hexa(0x2a22180d),
            git_added,
            git_modified: warning,
            git_deleted: danger,
            git_conflict: hex(0x8e5a86),
            filetype: FileTypeColors {
                rust: hex(0xb7522e),
                toml: hex(0x8a5a3c),
                markdown: hex(0x3f6e9e),
                git: hex(0xc4553a),
                c: hex(0x55627a),
                cpp: hex(0x2f6da8),
                go: hex(0x0a8baa),
                cmake: hex(0x2c5e9e),
                // The first-run frame's language chips.
                python: hex(0x3776ab),
                typescript: hex(0x3178c6),
                zig: hex(0xd08a26),
            },
            syntax: SyntaxTokens {
                keyword: hex(0xb85c3e),
                number: hex(0xa8641f),
                string: hex(0x5f7a2e),
                comment: hex(0xa79e8e),
                type_: hex(0x3f7a6e),
                function: hex(0x7a5a1e),
                constant: hex(0xa8641f),
                punctuation: hex(0x7a7062),
                tag: hex(0xb85c3e),
                attribute: hex(0x3f7a6e),
                title: hex(0x1f1b16),
            },
            flame: FlameTokens {
                system: hex(0xb5ac9e),
                hot: hex(0xe58a6c),
                palette: [hex(0x84b3ad), hex(0xd98e72), hex(0xd8b46e), hex(0xa3bd91), hex(0xc4a576)],
                text: hex(0x1f1b16),
            },
            flow: FlowTokens {
                canvas_bg: hex(0xf3ede2),
                chrome_bg: hex(0xfbf8f2),
                grid_minor: hexa(0x2a22180c),
                grid_major: hexa(0x2a221816),
                node_bg: hex(0xfffdf9),
                node_border: hex(0xd9cfbf),
                node_shadow: shadow(0., 6., 18., hexa(0x5a402826)),
                chip_bg: hex(0xf1eadd),
                head_agent: hex(0xf3dfd5),
                head_control: hex(0xe9e2f1),
                head_tool: hex(0xdfe7f1),
                head_trigger: hex(0xe2ead9),
                head_output: hex(0xf2e6cc),
                icon_control: hex(0x6b5a8e),
                icon_tool: hex(0x4f7ca8),
                icon_trigger: git_added,
                icon_output: warning,
                exec: hex(0x3a3329),
                delegate: accent,
                data: hex(0x4f7ca8),
                talk: hex(0x8a6fbf),
                port_fill: hex(0xfffdf9),
                selection: accent,
                marquee_fill: hexa(0xb85c3e17),
                pill_bg: hex(0xfffdf9),
                pill_border: hexa(0x2a221824),
                badge_bg: hex(0xf0d3c6),
                running: accent,
                done: git_added,
                failed: danger,
                queued: hex(0x968c7d),
            },
            terminal_ansi: [
                hex(0x3a3329),
                hex(0xb4483a),
                hex(0x5e8a52),
                hex(0xa57a22),
                hex(0x4f7ca8),
                hex(0x8e5a86),
                hex(0x3f7a6e),
                hex(0x968c7d),
                hex(0x5e564b),
                hex(0xc65a4a),
                hex(0x6f9c62),
                hex(0xb88b30),
                hex(0x6390bb),
                hex(0xa06c98),
                hex(0x4f8c80),
                hex(0xc3b9a8),
            ],
            terminal_selection: hexa(0xb85c3e38),
            brand_mark: "brand/dove-mark-ink.png",
            brand_logo: "brand/dove-logo-ink.png",
            ..Self::dusk()
        }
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

    /// How gpui-component draws popup menus (context, dropdown and tab
    /// menus) and tooltips: the dock menu's glass card, rows and keycaps.
    fn popup_style(&self) -> PopupStyle {
        PopupStyle {
            background: self.popover_bg,
            border: self.glass_border,
            backdrop_blur: self.popover_blur,
            shadows: self.popover_shadows(),
            font_family: self.ui_font.clone(),
            menu_radius: self.radius_popover,
            menu_padding: px(6.),
            menu_min_width: px(200.),
            menu_max_width: px(360.),
            row_height: px(30.),
            row_radius: px(8.),
            icon_size: px(15.),
            icon_color: self.text_secondary,
            text: self.text,
            text_size: self.ui_size,
            muted: self.text_muted,
            label_size: self.status_size,
            separator: self.border,
            separator_inset: px(8.),
            highlight: self.accent_tint,
            check: self.accent,
            disabled_opacity: 0.4,
            entrance: motion::spring_pop(),
            highlight_spring: motion::spring_move(),
            draw_native_menus: true,
            key_background: self.raised_bg,
            key_border: self.border_strong,
            key_text: self.text_secondary,
            key_font_family: self.mono_font.clone(),
            key_text_size: px(10.5),
            tooltip_radius: px(8.),
            tooltip_padding_x: px(9.),
            tooltip_padding_y: px(5.),
            tooltip_text: self.text_secondary,
            tooltip_text_size: px(12.),
            tooltip_line_height: px(16.),
            tooltip_offset: px(6.),
            tooltip_enter: TOOLTIP_ENTER,
            tooltip_rise: px(3.),
        }
    }

    /// The gpui-component theme file for these tokens.
    fn component_theme_json(&self) -> Value {
        let c = |color: Hsla| css(color);
        let syntax = &self.syntax;
        let style = |color: Hsla| json!({ "color": c(color) });
        json!({
            "name": "Dove",
            "author": "dove",
            "themes": [{
                "name": self.id.name(),
                "mode": if self.dark { "dark" } else { "light" },
                "font.family": self.ui_font,
                "font.size": f32::from(self.ui_size),
                "mono_font.family": self.mono_font,
                "mono_font.size": f32::from(self.mono_size),
                "radius": f32::from(self.radius_control) as usize,
                "radius.lg": f32::from(self.radius_pane) as usize,
                "shadow": false,
                "colors": {
                    "background": c(self.panel_bg),
                    "foreground": c(self.text),
                    "border": c(self.border),
                    "window_border": c(self.border_strong),
                    "ring": c(self.accent),
                    "caret": c(self.accent),
                    "selection.background": c(self.accent_border),
                    "accent.background": c(self.hover_bg),
                    "accent.foreground": c(self.text),
                    "muted.background": c(self.raised_bg),
                    "muted.foreground": c(self.text_muted),
                    "primary.background": c(self.primary),
                    "primary.foreground": c(self.on_primary),
                    "primary.hover.background": c(self.primary.opacity(0.9)),
                    "primary.active.background": c(self.primary.opacity(0.8)),
                    "secondary.background": c(self.raised_bg),
                    "secondary.foreground": c(self.text),
                    "secondary.hover.background": c(self.hover_bg),
                    "secondary.active.background": c(self.border_strong),
                    "danger.background": c(self.danger),
                    "danger.foreground": c(self.on_primary),
                    "warning.background": c(self.warning),
                    "success.background": c(self.git_added),
                    "info.background": c(self.link),
                    "input.border": c(self.border_strong),
                    "link.foreground": c(self.link),
                    "link.hover.foreground": c(self.link),
                    "link.active.foreground": c(self.link),
                    "list.background": c(self.panel_bg),
                    "list.active.background": c(self.accent_tint),
                    "list.active.border": c(self.accent_border),
                    "list.hover.background": c(self.hover_bg),
                    "list.even.background": c(self.panel_bg),
                    "list.head.background": c(self.panel_bg),
                    "popover.background": c(self.raised_bg),
                    "popover.foreground": c(self.text),
                    "panel.background": c(self.panel_bg),
                    "scrollbar.background": c(self.panel_bg.opacity(0.)),
                    "scrollbar.thumb.background": c(self.border_strong),
                    "scrollbar.thumb.hover.background": c(self.text_muted),
                    "tab.background": c(self.panel_bg.opacity(0.)),
                    "tab.foreground": c(self.text_secondary),
                    "tab.active.background": c(self.hover_bg),
                    "tab.active.foreground": c(self.text),
                    "tab_bar.background": c(self.panel_bg),
                    "title_bar.background": c(self.window_bg),
                    "title_bar.border": c(self.window_bg),
                    "drag_border": c(self.accent),
                    "drop_target.background": c(self.accent_tint),
                    "base.red": c(self.terminal_ansi[1]),
                    "base.green": c(self.terminal_ansi[2]),
                    "base.yellow": c(self.terminal_ansi[3]),
                    "base.blue": c(self.terminal_ansi[4]),
                    "base.magenta": c(self.terminal_ansi[5]),
                    "base.cyan": c(self.terminal_ansi[6]),
                },
                "highlight": {
                    // The pane island paints the surface, so the editor draws
                    // none of its own (it would square off the rounded
                    // corners and double a translucent surface).
                    "editor.background": c(self.panel_bg.opacity(0.)),
                    "editor.foreground": c(self.text),
                    // One soft clay row across the code and the gutter.
                    "editor.active_line.background": c(self.accent.opacity(0.063)),
                    // The gutter is in the pane's own colour, never a strip.
                    // It must be set: left unset it falls back to the
                    // editor background, which a transparent editor
                    // background resolves to the raised surface. It also
                    // covers code scrolled sideways under the line numbers,
                    // and the current row's tint is painted over it once.
                    "editor.gutter.background": c(self.panel_bg),
                    "editor.line_number": c(self.line_number),
                    "editor.active_line_number": c(self.text_secondary),
                    "editor.invisible": c(self.line_number.opacity(0.5)),
                    "created": c(self.git_added),
                    "modified": c(self.git_modified),
                    "deleted": c(self.git_deleted),
                    "conflict": c(self.git_conflict),
                    "error": c(self.danger),
                    "warning": c(self.warning),
                    "info": c(self.link),
                    "hint": c(self.text_muted),
                    "success": c(self.git_added),
                    "hidden": c(self.text_muted),
                    "ignored": c(self.text_muted),
                    "syntax": {
                        "attribute": style(syntax.attribute),
                        "boolean": style(syntax.constant),
                        "comment": style(syntax.comment),
                        "comment.doc": style(syntax.comment),
                        "constant": style(syntax.constant),
                        "constructor": style(syntax.type_),
                        "embedded": style(self.text),
                        "emphasis": { "font_style": "italic" },
                        "emphasis.strong": { "font_weight": 700 },
                        "function": style(syntax.function),
                        "keyword": style(syntax.keyword),
                        "label": style(syntax.keyword),
                        "link_text": { "color": c(self.link), "font_style": "underline" },
                        "link_uri": { "color": c(self.link) },
                        "number": style(syntax.number),
                        // Operators, brackets, separators and fields are
                        // plain ink in the design, not a dimmer shade.
                        "operator": style(self.text),
                        "property": style(self.text),
                        "punctuation": style(self.text),
                        "punctuation.bracket": style(self.text),
                        "punctuation.delimiter": style(self.text),
                        "string": style(syntax.string),
                        "string.escape": style(syntax.type_),
                        "string.regex": style(syntax.string),
                        "string.special": style(syntax.number),
                        "string.special.symbol": style(syntax.number),
                        "tag": style(syntax.tag),
                        "text.literal": style(syntax.string),
                        "title": { "color": c(syntax.title), "font_weight": 600 },
                        "type": style(syntax.type_),
                        "variable": style(self.text),
                        "variable.special": style(syntax.keyword),
                    }
                }
            }]
        })
    }
}

/// `#rrggbbaa` for a colour, as theme files spell them.
fn css(color: Hsla) -> String {
    let rgba = color.to_rgb();
    let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        channel(rgba.r),
        channel(rgba.g),
        channel(rgba.b),
        channel(rgba.a)
    )
}

struct ActiveTokens(Rc<Tokens>);

impl Global for ActiveTokens {}

/// The tokens of the active theme.
pub fn tokens(cx: &App) -> Rc<Tokens> {
    cx.global::<ActiveTokens>().0.clone()
}

pub fn active_theme(cx: &App) -> ThemeId {
    cx.global::<ActiveTokens>().0.id
}

/// The window material the tokens were built for.
struct ActiveMaterial(Material);

impl Global for ActiveMaterial {}

/// The material the window was opened with.
pub fn material(cx: &App) -> Material {
    cx.try_global::<ActiveMaterial>()
        .map(|material| material.0)
        .unwrap_or_default()
}

/// Whether the renderer draws `Styled::backdrop_blur`. Only DirectX does;
/// Metal and Blade draw the element without it.
const BACKDROP_BLUR_DRAWN: bool = cfg!(target_os = "windows");

/// `id`'s tokens for `material`. A Solid window is opaque, with no blurred
/// desktop behind it: panes become opaque. Glass with no blur under it shows
/// what is behind it sharp, so wherever none is drawn (Solid, which skips it
/// so it costs nothing, and renderers that cannot draw it) glass keeps a
/// near-opaque fill instead.
fn tokens_for(id: ThemeId, material: Material) -> Tokens {
    let mut tokens = id.tokens();
    if !material.is_translucent() {
        tokens.window_bg.a = 1.;
        tokens.panel_bg.a = 1.;
    }
    if !material.is_translucent() || !BACKDROP_BLUR_DRAWN {
        tokens.glass_bg.a = 0.95;
        tokens.popover_bg.a = 0.96;
        tokens.sheet_bg.a = 0.97;
        tokens.glass_blur = px(0.);
        tokens.popover_blur = px(0.);
        tokens.sheet_blur = px(0.);
        tokens.scrim_blur = px(0.);
    }
    tokens
}

/// Register dove's themes with gpui-component and activate `id`. `material`
/// decides whether surfaces are translucent; it stays for the session
/// because a window's background appearance is chosen when it opens (but see
/// [`set_material`]).
pub fn init(id: ThemeId, material: Material, cx: &mut App) {
    cx.set_global(ActiveMaterial(material));
    register(material, cx);
    // The first tooltip waits a moment; moving on to a neighbour within the
    // grace period switches to its tooltip at once.
    TooltipDefaults::new()
        .with_show_delay(TOOLTIP_DELAY)
        .with_grace_period(TOOLTIP_GRACE)
        .install(cx);
    apply(id, cx);
}

/// Rebuild the tokens and the component themes for `material`. For the lean
/// look (`crate::lean`), which turns Solid as the first window opens, before
/// its first frame, and sets that window's background to match.
pub fn set_material(material: Material, cx: &mut App) {
    if self::material(cx) == material {
        return;
    }
    cx.set_global(ActiveMaterial(material));
    register(material, cx);
    apply(active_theme(cx), cx);
}

/// Give gpui-component every theme's colours for `material`.
fn register(material: Material, cx: &mut App) {
    for theme in ThemeId::ALL {
        let json = tokens_for(theme, material).component_theme_json().to_string();
        if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(&json) {
            log::error!("failed to register theme {}: {err:#}", theme.name());
        }
    }
}

/// Switch to `id`, updating both dove's tokens and the component theme.
pub fn apply(id: ThemeId, cx: &mut App) {
    let tokens = Rc::new(tokens_for(id, material(cx)));
    cx.set_global(ActiveTokens(tokens.clone()));
    if let Some(config) = ThemeRegistry::global(cx).themes().get(id.name()).cloned() {
        Theme::update(cx, |theme| {
            theme.apply_config(&config);
            theme.font_family = tokens.ui_font.clone();
            theme.mono_font_family = tokens.mono_font.clone();
            theme.font_size = tokens.ui_size;
            theme.mono_font_size = tokens.mono_size;
            theme.radius = tokens.radius_control;
            theme.radius_lg = tokens.radius_pane;
            theme.window_radius = tokens.radius_window;
            theme.shadow = false;
        });
    }
    tokens.popup_style().install(cx);
    cx.refresh_windows();
}
