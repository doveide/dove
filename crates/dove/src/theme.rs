//! Every design token dove draws with: colours, radii, spacing and fonts.
//!
//! Views never name a colour or a size directly; they read [`Tokens`] through
//! [`tokens`]. The gpui-component theme (buttons, inputs, lists, the dock skin,
//! the editor's syntax colours) and the terminal palette are both derived from
//! the same tokens, so a redesign is a matter of editing this file.

use std::{path::Path, rc::Rc, time::Duration};

use crate::motion;

use gpui_kit::assets::IconName;

use dove_terminal::{TerminalPalette, TerminalStyle};
use gpui_kit::component::{Theme, ThemeRegistry, popup_style::PopupStyle, tooltip::TooltipDefaults};
use gpui_kit::*;
use serde_json::{Value, json};

/// The themes dove ships.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeId {
    /// Neutral dark grey, the default.
    #[default]
    Dark,
    /// Neutral light grey.
    Light,
}

impl ThemeId {
    pub const ALL: [ThemeId; 2] = [ThemeId::Dark, ThemeId::Light];

    pub fn name(self) -> &'static str {
        match self {
            ThemeId::Dark => "Dark",
            ThemeId::Light => "Light",
        }
    }

    /// The theme with this name. Names stored by earlier versions
    /// ("Dusk", "Ivory", "Dove Dark", "Dove Light") map to their successors.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Dark" | "Dusk" | "Dove Dark" => Some(ThemeId::Dark),
            "Light" | "Ivory" | "Dove Light" => Some(ThemeId::Light),
            _ => None,
        }
    }

    fn tokens(self) -> Tokens {
        match self {
            ThemeId::Dark => Tokens::dark(),
            ThemeId::Light => Tokens::light(),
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
        // Settings › Appearance › File type icons off: one plain page.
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
        // Lock files written in TOML read as TOML, as the design shows Cargo.lock.
        if is("Cargo.lock") || is("poetry.lock") {
            return (FileGlyph::Brand(ICON_TOML), Some(ft.toml));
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
    /// The window behind every pane.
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
    /// flight bar, the flight sheet and the nest hint bar. Zero: the window
    /// is opaque, so no blur is drawn at all.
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
    pub top_strip_height: Pixels,
    pub dock_bar_height: Pixels,
    pub dock_bar_width: Pixels,
    /// Distance from the window's bottom edge to the dock bar.
    pub dock_bar_bottom: Pixels,
    /// Popovers, the files drawer, nest cards and the hint bar.
    pub radius_popover: Pixels,
    /// Stroke of the focused pane (accent_border colour).
    pub pane_focus_border: Pixels,
    /// Stroke of the selected nest card (accent colour).
    pub nest_card_border: Pixels,
    pub nest_card_width: Pixels,
    pub nest_card_height: Pixels,
    pub hint_bar_height: Pixels,
    /// The docks' design sizes (a 1440 × 900 frame), the largest a dock
    /// takes on its own: a smaller window gives it its share of the window
    /// down to its minimum below (`panes::skin::default_dock_size`).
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
    /// Row height of the code editor (the design's 20px rows at the 12.5px
    /// mono size).
    pub editor_line_height: Pixels,
    /// The code editor's line numbers, a touch smaller than the code.
    pub line_number_size: Pixels,
    pub chip_size: Pixels,
    pub terminal_line_height: f32,
    /// Whether code draws ligatures (`=>`, `!=` as one glyph): Settings ›
    /// Appearance › Combine symbols.
    pub code_ligatures: bool,
    /// Settings › Appearance › Density: Compact fits more on small screens
    /// (see [`Self::tree_row`], [`Self::editor_bar`], [`Self::panel_bar`]).
    pub compact: bool,
    /// Settings › Appearance › File type icons: off, every file gets the
    /// same plain icon ([`Self::file_icon`]).
    pub file_icons: bool,
    /// Settings › Appearance › Show which agent touched a file: the agents'
    /// marks in Files and on tabs.
    pub agent_labels: bool,
    /// Project avatar tiles (the top bar's project chip, the project
    /// picker): the same eight hues in every theme.
    pub avatars: [Hsla; 8],

    // The window's chrome and its inks (design: "new dove.figcraft").
    /// The top bar, side panels, tab bars and the status bar.
    pub chrome_bg: Hsla,
    /// The 1px lines between the window's regions: the window's own fill,
    /// showing through the gaps between them.
    pub hairline: Hsla,
    /// Text fields sunk into a surface: the commit message, a reply box.
    pub input_bg: Hsla,
    pub tooltip_bg: Hsla,
    /// The dove mark's tile in the top bar.
    pub mark_bg: Hsla,
    /// The faintest ink: line numbers, paths beside names, hints.
    pub text_faint: Hsla,
    /// Code and terminal text.
    pub code_text: Hsla,
    /// The text of a removed line in a diff: code ink washed toward red.
    pub removed_text: Hsla,
    /// Light red ink for error text set in code: a failed assertion, a
    /// path that is in the way. Reads on dark fills where `red` is too hot.
    pub error_text: Hsla,
    /// A line an agent removed, struck through inside the editor: dimmer
    /// than a diff's removed line, so the kept code reads first.
    pub struck_text: Hsla,
    /// A banner that needs you over the code ("changed on disk while you
    /// had unsaved edits"): a warm, dark yellow.
    pub warning_surface: Hsla,
    /// A card that reports a failure over the code (the debugger's "Paused
    /// on a panic"): a dark, warm red.
    pub error_surface: Hsla,
    /// Ink on a flag filled with a role's hue (the "Worker" flag at an
    /// agent's caret): a dark wine on the dark theme, white on the light.
    pub flag_ink: Hsla,
    /// The design's hues. Each means one thing everywhere: red fails,
    /// deletes and stops; yellow needs you; green passed, added and done;
    /// blue selects and links; pink is a Worker and its edits; teal a
    /// Reviewer; indigo a Tester; purple is AI.
    pub red: Hsla,
    pub yellow: Hsla,
    pub green: Hsla,
    pub blue: Hsla,
    pub pink: Hsla,
    pub teal: Hsla,
    pub indigo: Hsla,
    pub purple: Hsla,
    /// What [`Tokens::veil`] tints with: white on a dark theme, black on a
    /// light one.
    pub veil_base: Hsla,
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

impl Tokens {
    /// One of the design's translucent overlays, `#ffffffNN` on the dark
    /// theme (black on the light one): hovers, fields, chips, tracks.
    pub fn veil(&self, alpha: u8) -> Hsla {
        with_alpha(self.veil_base, alpha)
    }

    /// A drop shadow `0 y blur` in black at `alpha` (`#000000NN`), a third
    /// as dark on the light theme.
    pub fn drop_shadow(&self, y: f32, blur: f32, alpha: u8) -> BoxShadow {
        let alpha = if self.dark { alpha } else { alpha / 3 };
        shadow(0., y, blur, with_alpha(hex(0x000000), alpha))
    }

    /// A sunken fill in black at `alpha` (`#000000NN`): fields on a card,
    /// a popup's footer. Half as dark on the light theme.
    pub fn shade(&self, alpha: u8) -> Hsla {
        with_alpha(hex(0x000000), if self.dark { alpha } else { alpha / 2 })
    }
}

/// `color` at the design's alpha byte: `#30d15814` is
/// `with_alpha(t.green, 0x14)`.
pub fn with_alpha(color: Hsla, alpha: u8) -> Hsla {
    Hsla { a: f32::from(alpha) / 255., ..color }
}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn hexa(value: u32) -> Hsla {
    rgba(value).into()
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

/// How long the pointer rests on something before its tooltip shows.
const TOOLTIP_DELAY: Duration = Duration::from_millis(350);
/// How long a tooltip stays after the pointer leaves, during which the next
/// one shows without the delay.
const TOOLTIP_GRACE: Duration = Duration::from_millis(250);
/// A tooltip's fade and rise.
const TOOLTIP_ENTER: Duration = Duration::from_millis(120);

impl Tokens {
    /// The design's palette ("new dove.figcraft"): neutral greys, with a
    /// hue for each meaning.
    pub fn dark() -> Self {
        let red = hex(0xff453a);
        let yellow = hex(0xffd60a);
        let green = hex(0x30d158);
        let blue = hex(0x409cff);
        let pink = hex(0xff6482);
        let teal = hex(0x63e6e2);
        let indigo = hex(0x7d7aff);
        let purple = hex(0xbf5af2);
        let text = hex(0xececf1);
        let chrome_bg = hex(0x1c1c1e);
        let panel_bg = hex(0x232326);
        let raised_bg = hex(0x2c2c2e);
        Self {
            id: ThemeId::Dark,
            dark: true,
            window_bg: chrome_bg,
            panel_bg,
            raised_bg,
            hover_bg: hexa(0xffffff0d),
            border: hexa(0xffffff14),
            border_strong: hexa(0xffffff1f),
            // No glass in this design: floating surfaces are opaque cards.
            glass_bg: raised_bg,
            glass_border: hexa(0xffffff1f),
            shadow: hexa(0x00000080),
            scrim: hexa(0x00000066),
            popover_bg: raised_bg,
            sheet_bg: panel_bg,
            glass_blur: px(0.),
            popover_blur: px(0.),
            sheet_blur: px(0.),
            scrim_blur: px(0.),
            bar_shadow: shadow(0., 8., 20., hexa(0x00000080)),
            popover_shadow: shadow(0., 14., 36., hexa(0x000000b0)),
            popover_ring: ring(hexa(0x00000000)),
            sheet_shadow: shadow(0., 24., 60., hexa(0x00000080)),
            pane_focus_shadow: shadow(0., 0., 0., hexa(0x00000000)),
            nest_card_shadow: shadow(0., 6., 16., hexa(0x00000066)),
            agent_stack_bg: hexa(0xffffff0d),
            agent_stack_ring: chrome_bg,
            agent_stack_shadow: shadow(0., 0., 0., hexa(0x00000000)),
            text,
            text_secondary: hex(0xaeaeb2),
            text_muted: hex(0x8e8e93),
            line_number: hex(0x636366),
            accent: blue,
            accent_tint: hexa(0x409cff24),
            accent_border: hexa(0x409cff80),
            link: blue,
            primary: text,
            on_primary: chrome_bg,
            danger: red,
            warning: yellow,
            status_done: green,
            well_bg: hexa(0x0000004d),
            pill_bg: hexa(0xffffff14),
            git_added: green,
            git_modified: hex(0xe5c07b),
            git_deleted: red,
            git_conflict: hex(0xff9f0a),
            filetype: FileTypeColors {
                rust: hex(0xe8875a),
                toml: hex(0xc9763f),
                markdown: hex(0x61a3e6),
                git: hex(0xf05032),
                c: hex(0xa8b9cc),
                cpp: hex(0x6fa8dc),
                go: hex(0x5dc9e2),
                cmake: hex(0x7fa7d9),
                python: hex(0x7ea9d6),
                typescript: hex(0x6fa3e0),
                zig: hex(0xe3a64e),
            },
            syntax: SyntaxTokens {
                keyword: hex(0xa3b5ff),
                number: hex(0xf5b48a),
                string: hex(0xa8d8a0),
                comment: hex(0x7f8c98),
                type_: hex(0x7fd8cf),
                function: hex(0xf0cf8e),
                constant: hex(0xf5b48a),
                punctuation: hex(0xd6d6db),
                tag: hex(0xa3b5ff),
                attribute: hex(0x7fd8cf),
                title: text,
            },
            flame: FlameTokens {
                system: hex(0x5a5a5e),
                hot: red,
                palette: [hex(0x3f8f8a), hex(0x4f6fc4), hex(0xb8934a), hex(0x4f9a6e), hex(0x8a5ab8)],
                text: chrome_bg,
            },
            flow: FlowTokens {
                canvas_bg: chrome_bg,
                chrome_bg,
                grid_minor: hexa(0xffffff07),
                grid_major: hexa(0xffffff0e),
                node_bg: raised_bg,
                node_border: hexa(0xffffff1f),
                node_shadow: shadow(0., 6., 18., hexa(0x00000066)),
                chip_bg: hexa(0xffffff12),
                head_agent: hexa(0xff648229),
                head_control: hexa(0xbf5af229),
                head_tool: hexa(0x409cff29),
                head_trigger: hexa(0x30d15829),
                head_output: hexa(0xffd60a29),
                icon_control: purple,
                icon_tool: blue,
                icon_trigger: green,
                icon_output: yellow,
                exec: text,
                delegate: pink,
                data: blue,
                talk: purple,
                port_fill: chrome_bg,
                selection: blue,
                marquee_fill: hexa(0x409cff1a),
                pill_bg: raised_bg,
                pill_border: hexa(0xffffff1f),
                badge_bg: hexa(0xffffff1a),
                running: blue,
                done: green,
                failed: red,
                queued: hex(0x8e8e93),
            },
            terminal_ansi: [
                hex(0x3a3a3c),
                red,
                green,
                yellow,
                blue,
                purple,
                teal,
                hex(0xd6d6db),
                hex(0x636366),
                hex(0xff6961),
                hex(0x4ee07a),
                hex(0xffe14d),
                hex(0x6cb4ff),
                hex(0xd183f5),
                hex(0x8cf0ec),
                text,
            ],
            terminal_selection: hexa(0x409cff4d),
            radius_window: px(12.),
            radius_pane: px(10.),
            radius_control: px(6.),
            radius_sheet: px(12.),
            radius_bar: px(9.),
            pane_gap: px(1.),
            top_strip_height: px(44.),
            dock_bar_height: px(56.),
            dock_bar_width: px(840.),
            dock_bar_bottom: px(18.),
            radius_popover: px(10.),
            pane_focus_border: px(1.),
            nest_card_border: px(2.),
            nest_card_width: px(310.),
            nest_card_height: px(296.),
            hint_bar_height: px(44.),
            left_dock_width: px(264.),
            right_dock_width: px(344.),
            bottom_dock_height: px(270.),
            left_dock_min_width: px(200.),
            right_dock_min_width: px(280.),
            bottom_dock_min_height: px(160.),
            reading_width: px(720.),
            brand_mark: "brand/dove-mark-cream.png",
            brand_logo: "brand/dove-logo-cream.png",
            flock_tile: hex(0xf2f2f2),
            flock_mark: chrome_bg,
            ui_font: UI_FONT.into(),
            mono_font: MONO_FONT.into(),
            ui_size: px(13.),
            row_size: px(12.5),
            status_size: px(11.5),
            mono_size: px(12.5),
            editor_line_height: px(20.),
            line_number_size: px(11.5),
            chip_size: px(11.),
            terminal_line_height: 1.6,
            code_ligatures: true,
            compact: false,
            file_icons: true,
            agent_labels: true,
            // The design's tiles (frame 7235: sp-site, new, aracari, blog,
            // dove), in the slots `projects::model::hue` gives those names.
            avatars: [
                hex(0x3e7d5a),
                hex(0x4a7c86),
                hex(0xc4862f),
                hex(0x6b4fa0),
                hex(0x8a6a3c),
                hex(0xc44f6a),
                hex(0xb4483a),
                hex(0x3a6fc4),
            ],
            chrome_bg,
            hairline: hex(0x38383a),
            input_bg: hex(0x1a1a1c),
            tooltip_bg: hex(0x3a3a3c),
            mark_bg: hex(0xf2f2f2),
            text_faint: hex(0x636366),
            code_text: hex(0xd6d6db),
            removed_text: hex(0xc99a96),
            error_text: hex(0xffb4ae),
            struck_text: hex(0x9a6a6a),
            warning_surface: hex(0x2f2a1a),
            error_surface: hex(0x2e1d1c),
            flag_ink: hex(0x3a0a1a),
            red,
            yellow,
            green,
            blue,
            pink,
            teal,
            indigo,
            purple,
            veil_base: hex(0xffffff),
            control_height: px(26.),
            control_icon_size: px(14.),
            control_text_size: px(12.),
            view_header_height: px(44.),
        }
    }

    /// The dark palette's light counterpart: the same roles and hues, dark
    /// enough to read on white.
    pub fn light() -> Self {
        let red = hex(0xe5332a);
        let yellow = hex(0xb88700);
        let green = hex(0x1f9d48);
        let blue = hex(0x0a6cff);
        let pink = hex(0xe5385a);
        let teal = hex(0x15a3a0);
        let indigo = hex(0x5856d6);
        let purple = hex(0xa13fd4);
        let text = hex(0x1c1c1e);
        let chrome_bg = hex(0xf2f2f4);
        let panel_bg = hex(0xffffff);
        let raised_bg = hex(0xffffff);
        Self {
            id: ThemeId::Light,
            dark: false,
            window_bg: chrome_bg,
            panel_bg,
            raised_bg,
            hover_bg: hexa(0x0000000d),
            border: hexa(0x00000014),
            border_strong: hexa(0x0000001f),
            glass_bg: raised_bg,
            glass_border: hexa(0x0000001f),
            shadow: hexa(0x00000033),
            scrim: hexa(0x00000033),
            popover_bg: raised_bg,
            sheet_bg: panel_bg,
            bar_shadow: shadow(0., 8., 20., hexa(0x0000002a)),
            popover_shadow: shadow(0., 14., 36., hexa(0x0000003a)),
            sheet_shadow: shadow(0., 24., 60., hexa(0x0000002a)),
            nest_card_shadow: shadow(0., 6., 16., hexa(0x00000022)),
            agent_stack_bg: hexa(0x0000000d),
            agent_stack_ring: chrome_bg,
            text,
            text_secondary: hex(0x48484a),
            text_muted: hex(0x6e6e73),
            line_number: hex(0xaeaeb2),
            accent: blue,
            accent_tint: hexa(0x0a6cff1f),
            accent_border: hexa(0x0a6cff80),
            link: blue,
            primary: text,
            on_primary: hex(0xffffff),
            danger: red,
            warning: yellow,
            status_done: green,
            well_bg: hexa(0x0000000a),
            pill_bg: hexa(0x00000012),
            git_added: green,
            git_modified: hex(0xa8741a),
            git_deleted: red,
            git_conflict: hex(0xc4620a),
            filetype: FileTypeColors {
                rust: hex(0xc4562a),
                toml: hex(0x9a5a2f),
                markdown: hex(0x2f6fc4),
                git: hex(0xd8432a),
                c: hex(0x55627a),
                cpp: hex(0x2f6da8),
                go: hex(0x0a8baa),
                cmake: hex(0x2c5e9e),
                python: hex(0x3776ab),
                typescript: hex(0x3178c6),
                zig: hex(0xd08a26),
            },
            syntax: SyntaxTokens {
                keyword: hex(0x3d4fd1),
                number: hex(0xb8541f),
                string: hex(0x2f7a2e),
                comment: hex(0x7a8590),
                type_: hex(0x0f7f78),
                function: hex(0x8a5a00),
                constant: hex(0xb8541f),
                punctuation: hex(0x3a3a3c),
                tag: hex(0x3d4fd1),
                attribute: hex(0x0f7f78),
                title: text,
            },
            flame: FlameTokens {
                system: hex(0xaeaeb2),
                hot: red,
                palette: [hex(0x7fc4bf), hex(0x8fa6e6), hex(0xe0c07a), hex(0x8fcf9f), hex(0xc39fe6)],
                text,
            },
            flow: FlowTokens {
                canvas_bg: chrome_bg,
                chrome_bg: panel_bg,
                grid_minor: hexa(0x0000000a),
                grid_major: hexa(0x00000014),
                node_bg: panel_bg,
                node_border: hexa(0x0000001f),
                node_shadow: shadow(0., 6., 18., hexa(0x00000022)),
                chip_bg: hexa(0x00000012),
                head_agent: hexa(0xe5385a1f),
                head_control: hexa(0xa13fd41f),
                head_tool: hexa(0x0a6cff1f),
                head_trigger: hexa(0x1f9d481f),
                head_output: hexa(0xb887001f),
                icon_control: purple,
                icon_tool: blue,
                icon_trigger: green,
                icon_output: yellow,
                exec: text,
                delegate: pink,
                data: blue,
                talk: purple,
                port_fill: panel_bg,
                selection: blue,
                marquee_fill: hexa(0x0a6cff17),
                pill_bg: panel_bg,
                pill_border: hexa(0x0000001f),
                badge_bg: hexa(0x00000014),
                running: blue,
                done: green,
                failed: red,
                queued: hex(0x6e6e73),
            },
            terminal_ansi: [
                hex(0x3a3a3c),
                red,
                green,
                yellow,
                blue,
                purple,
                teal,
                hex(0x6e6e73),
                hex(0x8e8e93),
                hex(0xff453a),
                hex(0x30b158),
                hex(0xd49d00),
                hex(0x409cff),
                hex(0xbf5af2),
                hex(0x1fbab6),
                text,
            ],
            terminal_selection: hexa(0x0a6cff33),
            brand_mark: "brand/dove-mark-ink.png",
            brand_logo: "brand/dove-logo-ink.png",
            flock_tile: text,
            flock_mark: chrome_bg,
            chrome_bg,
            hairline: hex(0xd8d8dc),
            input_bg: hex(0xffffff),
            tooltip_bg: hex(0x3a3a3c),
            mark_bg: text,
            text_faint: hex(0xaeaeb2),
            code_text: hex(0x2c2c2e),
            removed_text: hex(0x8a3b35),
            error_text: hex(0xb3261e),
            struck_text: hex(0xb07a76),
            warning_surface: hex(0xfbf1cf),
            error_surface: hex(0xfce8e6),
            flag_ink: hex(0xffffff),
            red,
            yellow,
            green,
            blue,
            pink,
            teal,
            indigo,
            purple,
            veil_base: hex(0x000000),
            ..Self::dark()
        }
    }

    /// A Files or Outline row's height: 24px, 20 when compact.
    pub fn tree_row(&self) -> f32 {
        if self.compact { 20. } else { 24. }
    }

    /// The editor tabs' bar: 38px, 32 when compact.
    pub fn editor_bar(&self) -> Pixels {
        px(if self.compact { 32. } else { 38. })
    }

    /// A dock panel's tab bar (the bottom panel's): 36px, 30 when compact.
    pub fn panel_bar(&self) -> Pixels {
        px(if self.compact { 30. } else { 36. })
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
    /// menus) and tooltips: the design's context menu (frame "Right-click in
    /// code"): a raised card with 26px rows, mono shortcuts in plain ink and
    /// no keycaps; tooltips a lighter card.
    fn popup_style(&self) -> PopupStyle {
        PopupStyle {
            background: self.raised_bg,
            border: self.veil(0x1f),
            backdrop_blur: px(0.),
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
            separator: self.veil(0x14),
            separator_inset: px(6.),
            highlight: self.veil(0x17),
            check: self.blue,
            disabled_opacity: 0.4,
            entrance: motion::spring_pop(),
            highlight_spring: motion::spring_move(),
            draw_native_menus: true,
            key_text: self.text_muted,
            key_font_family: self.mono_font.clone(),
            key_text_size: px(11.),
            tooltip_radius: px(6.),
            tooltip_background: self.tooltip_bg,
            tooltip_border: with_alpha(hexa(0xffffffff), 0x1a),
            tooltip_padding_x: px(8.),
            tooltip_padding_y: px(4.),
            tooltip_text: hex(0xececf1),
            tooltip_text_size: px(11.5),
            tooltip_line_height: px(15.),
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
                    // The code's selection band: the accent at 0x29 (4315, 11325).
                    "selection.background": c(with_alpha(self.accent_border, 0x29)),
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
                    // The design draws no tint on the cursor's row ("Dove
                    // IDE · Code view", "Typing: completions…").
                    "editor.active_line.background": c(self.accent.opacity(0.)),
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

/// `id`'s tokens, with the user's look (Settings › Appearance) on them. The
/// window is opaque, with no blurred desktop behind it: panes are opaque,
/// glass draws no backdrop blur (so it costs nothing) and keeps a
/// near-opaque fill instead.
fn tokens_for(id: ThemeId) -> Tokens {
    let mut tokens = id.tokens();
    tokens.window_bg.a = 1.;
    tokens.panel_bg.a = 1.;
    tokens.glass_bg.a = 0.95;
    tokens.popover_bg.a = 0.96;
    tokens.sheet_bg.a = 0.97;
    tokens.glass_blur = px(0.);
    tokens.popover_blur = px(0.);
    tokens.sheet_blur = px(0.);
    tokens.scrim_blur = px(0.);
    Look::read().apply(&mut tokens);
    tokens
}

/// The accent colours Settings › Appearance offers, in the swatches' order.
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

    /// The value stored in `appearance.accent`.
    pub fn id(self) -> &'static str {
        match self {
            Accent::Blue => "blue",
            Accent::Purple => "purple",
            Accent::Pink => "pink",
            Accent::Yellow => "yellow",
            Accent::Green => "green",
            Accent::Graphite => "graphite",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Accent::Blue => "Blue",
            Accent::Purple => "Purple",
            Accent::Pink => "Pink",
            Accent::Yellow => "Yellow",
            Accent::Green => "Green",
            Accent::Graphite => "Graphite",
        }
    }

    /// The stored accent; blue for anything else.
    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|accent| accent.id() == id).unwrap_or(Accent::Blue)
    }

    /// Its colour in a dark or a light theme (the light one a step deeper,
    /// as the light theme's own blue is).
    pub fn color(self, dark: bool) -> Hsla {
        hex(match (self, dark) {
            (Accent::Blue, true) => 0x409cff,
            (Accent::Blue, false) => 0x0a6cff,
            (Accent::Purple, true) => 0xbf5af2,
            (Accent::Purple, false) => 0xaf52de,
            (Accent::Pink, true) => 0xff6482,
            (Accent::Pink, false) => 0xff2d55,
            (Accent::Yellow, true) => 0xffd60a,
            (Accent::Yellow, false) => 0xd9a400,
            (Accent::Green, true) => 0x30d158,
            (Accent::Green, false) => 0x248a3d,
            (Accent::Graphite, _) => 0x8e8e93,
        })
    }
}

/// What Settings › Appearance changes in the tokens.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    accent: Accent,
    code_font: String,
    code_size: f32,
    line_height: f32,
    ligatures: bool,
    compact: bool,
    file_icons: bool,
    agent_labels: bool,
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
            compact: get::<String>("appearance.density", None) == "compact",
            file_icons: get("appearance.file_icons", None),
            agent_labels: get("appearance.agent_labels", None),
        }
    }

    /// Put this look on `tokens`. The accent is the design's blue wherever
    /// it selects, links or rings; the code's rows keep their proportion to
    /// its size (20px at 12.5).
    fn apply(&self, tokens: &mut Tokens) {
        if self.accent != Accent::Blue {
            let color = self.accent.color(tokens.dark);
            tokens.accent = color;
            tokens.accent_tint = with_alpha(color, if tokens.dark { 0x24 } else { 0x1f });
            tokens.accent_border = with_alpha(color, 0x80);
            tokens.link = color;
            tokens.blue = color;
        }
        if !self.code_font.trim().is_empty() {
            tokens.mono_font = self.code_font.trim().to_owned().into();
        }
        let size = if self.code_size.is_finite() && self.code_size > 0. { self.code_size.clamp(8., 32.) } else { 12.5 };
        let line_height =
            if self.line_height.is_finite() && self.line_height > 0. { self.line_height.clamp(1., 3.) } else { 1.6 };
        tokens.mono_size = px(size);
        tokens.line_number_size = px(size - 1.);
        tokens.editor_line_height = px((size * line_height).round());
        tokens.code_ligatures = self.ligatures;
        tokens.compact = self.compact;
        tokens.file_icons = self.file_icons;
        tokens.agent_labels = self.agent_labels;
    }
}

impl Tokens {
    /// The font features code is drawn with: no ligatures when they are off.
    pub fn code_features(&self) -> FontFeatures {
        if self.code_ligatures { FontFeatures::default() } else { FontFeatures::disable_ligatures() }
    }
}

/// What `appearance.theme` asks for: a theme, or the system's.
pub use crate::first_run::theme_choice::ThemeChoice as ThemePreference;

/// The stored theme preference ("dark", "light", "system"; the old
/// "Dark", "Light", "System" too).
pub fn preference(_: &App) -> ThemePreference {
    parse_preference(&crate::settings::store::get::<String>("appearance.theme", None))
}

fn parse_preference(stored: &str) -> ThemePreference {
    match stored.to_ascii_lowercase().as_str() {
        "light" | "ivory" | "dove light" => ThemePreference::Light,
        "system" | "auto" => ThemePreference::System,
        _ => ThemePreference::Dark,
    }
}

/// Store `preference` for every project and switch to it.
pub fn set_preference(preference: ThemePreference, cx: &mut App) {
    let value = match preference {
        ThemePreference::Dark => "dark",
        ThemePreference::Light => "light",
        ThemePreference::System => "system",
    };
    // The write runs the setting's `on_change`: `apply_preference`.
    crate::settings::store::set("appearance.theme", &crate::settings::store::Scope::User, Some(value.into()), cx);
}

/// Draw with the stored preference (following the system's appearance when
/// it says so).
pub fn apply_preference(cx: &mut App) {
    let id = preference(cx).resolve(cx.window_appearance());
    crate::first_run::theme_choice::apply_theme(id, cx);
}

/// Settings › Appearance changed the look (accent, code font, size, line
/// height, ligatures, density): rebuild the tokens and the component themes
/// with it.
pub fn apply_look(cx: &mut App) {
    register(cx);
    apply(active_theme(cx), cx);
}

/// Register dove's themes with gpui-component and activate `id`.
pub fn init(id: ThemeId, cx: &mut App) {
    register(cx);
    // The first tooltip waits a moment; moving on to a neighbour within the
    // grace period switches to its tooltip at once.
    TooltipDefaults::new()
        .with_show_delay(TOOLTIP_DELAY)
        .with_grace_period(TOOLTIP_GRACE)
        .install(cx);
    apply(id, cx);
}

/// Give gpui-component every theme's colours.
fn register(cx: &mut App) {
    for theme in ThemeId::ALL {
        let json = tokens_for(theme).component_theme_json().to_string();
        if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(&json) {
            log::error!("failed to register theme {}: {err:#}", theme.name());
        }
    }
}

/// Switch to `id`, updating both dove's tokens and the component theme.
pub fn apply(id: ThemeId, cx: &mut App) {
    let tokens = Rc::new(tokens_for(id));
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
    crate::panes::file::install_completion_look(&tokens, cx);
    cx.refresh_windows();
}
