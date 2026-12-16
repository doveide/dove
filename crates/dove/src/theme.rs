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

/// The little window Settings › Appearance draws for a theme (frame 97254's
/// "themes" cell): a side bar of three lines and a code area of four. A
/// fixed picture of the theme, the same whichever theme draws it.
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

impl ThemeId {
    pub fn preview(self) -> ThemePreview {
        match self {
            ThemeId::Dark => ThemePreview {
                side: hex(0x1c1c1e),
                code: hex(0x232326),
                side_line: hex(0x48484a),
                code_line: hex(0x636366),
                accent: hex(0x409cff),
                keyword: hex(0xa3b5ff),
                function: hex(0xf0cf8e),
            },
            ThemeId::Light => ThemePreview {
                side: hex(0xe5e5ea),
                code: hex(0xffffff),
                side_line: hex(0xc7c7cc),
                code_line: hex(0xc7c7cc),
                accent: hex(0x0a84ff),
                keyword: hex(0x5e5ce6),
                function: hex(0xff9f0a),
            },
        }
    }

    /// The "Match the system" card's halves: the dark code area beside the
    /// light window's grey.
    pub fn system_preview() -> (Hsla, Hsla) {
        (hex(0x232326), hex(0xf2f2f7))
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
    /// Machine code (the Binary design's listings): registers, immediates
    /// and addresses in operands, branch and call mnemonics, and the
    /// instruction's own address.
    pub register: Hsla,
    pub immediate: Hsla,
    pub branch: Hsla,
    pub address: Hsla,
    /// The address of the selected instruction.
    pub address_selected: Hsla,
    /// The address of the instruction a paused program stopped at.
    pub address_paused: Hsla,
    /// Bytes of the selected C line's other instructions.
    pub byte_related: Hsla,
    /// String literals in the Binary view (its strings, its C).
    pub literal: Hsla,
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
// Some fields are read only by the rebuilt flow editor (FlowEditor,
// landing); remove this, and the old group fields it no longer reads, when
// it does.
#[allow(dead_code)]
pub struct FlowTokens {
    /// The canvas under the grid.
    pub canvas_bg: Hsla,
    /// The editor's title bar, palette and inspector.
    pub chrome_bg: Hsla,
    /// Grid lines every 24px, and every fifth one.
    pub grid_minor: Hsla,
    pub grid_major: Hsla,
    pub node_bg: Hsla,
    /// The selected node's card.
    pub node_bg_selected: Hsla,
    pub node_border: Hsla,
    pub node_shadow: BoxShadow,
    /// A node card's model select.
    pub chip_bg: Hsla,
    /// A node card's tool chips.
    pub tool_chip_bg: Hsla,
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
    /// Pins by what they carry: text, files, yes / no, a list.
    pub pin_text: Hsla,
    pub pin_files: Hsla,
    pub pin_yesno: Hsla,
    pub pin_list: Hsla,
    /// The dashed "can ask" wire.
    pub ask: Hsla,
    /// A yes / no node's two outgoing wires.
    pub wire_yes: Hsla,
    pub wire_no: Hsla,
    /// Nodes and wires Build with AI added (dashed).
    pub ai: Hsla,
    /// The grey node head hue (commands, tests, builds).
    pub grey: Hsla,
    /// Inside a ring port.
    pub port_fill: Hsla,
    /// The selected node's or wire's ring.
    pub selection: Hsla,
    pub marquee_fill: Hsla,
    /// Wire label pills.
    pub pill_bg: Hsla,
    pub pill_border: Hsla,
    /// The canvas's legend and zoom cards.
    pub legend_bg: Hsla,
    pub legend_border: Hsla,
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
    /// Programs, libraries and what they come in (the Binary design's
    /// file-type icons).
    pub exe: Hsla,
    pub dll: Hsla,
    pub android: Hsla,
    pub hex: Hsla,
    pub zip: Hsla,
    pub settings: Hsla,
    pub javaclass: Hsla,
    pub console: Hsla,
    pub disc: Hsla,
    pub webassembly: Hsla,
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
const ICON_EXE: &str = "icons/filetypes/exe.svg";
const ICON_DLL: &str = "icons/filetypes/dll.svg";
const ICON_ANDROID: &str = "icons/filetypes/android.svg";
const ICON_HEX: &str = "icons/filetypes/hex.svg";
const ICON_ZIP: &str = "icons/filetypes/zip.svg";
const ICON_SETTINGS: &str = "icons/filetypes/settings.svg";
const ICON_JAVACLASS: &str = "icons/filetypes/javaclass.svg";
const ICON_CONSOLE: &str = "icons/filetypes/console.svg";
const ICON_DISC: &str = "icons/filetypes/disc.svg";
const ICON_WEBASSEMBLY: &str = "icons/filetypes/webassembly.svg";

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
        // An app's manifest and resource table, an Apple property list, a
        // PlayStation disc's boot file: what the Binary view's trees show.
        if is("AndroidManifest.xml") || is("resources.arsc") || is("SYSTEM.CNF") {
            return (FileGlyph::Brand(ICON_SETTINGS), Some(ft.settings));
        }
        // Versioned shared libraries ("libssl.so.3").
        if name.contains(".so.") {
            return (FileGlyph::Brand(ICON_DLL), Some(ft.dll));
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
        } else if ext(&["exe", "sys", "efi", "com", "scr"]) {
            // Programs and libraries: the Binary view reads them.
            (FileGlyph::Brand(ICON_EXE), Some(ft.exe))
        } else if ext(&["dll", "so", "dylib", "ocx", "cpl"]) {
            (FileGlyph::Brand(ICON_DLL), Some(ft.dll))
        } else if ext(&["apk", "apks", "xapk"]) {
            (FileGlyph::Brand(ICON_ANDROID), Some(ft.android))
        } else if ext(&["zip", "ipa", "ipsw", "aab"]) {
            (FileGlyph::Brand(ICON_ZIP), Some(ft.zip))
        } else if ext(&["dex", "class", "jar"]) {
            (FileGlyph::Brand(ICON_JAVACLASS), Some(ft.javaclass))
        } else if ext(&["wasm"]) {
            (FileGlyph::Brand(ICON_WEBASSEMBLY), Some(ft.webassembly))
        } else if ext(&["elf", "xbe", "xex", "self", "nro", "nso"]) {
            (FileGlyph::Brand(ICON_CONSOLE), Some(ft.console))
        } else if ext(&["iso", "cso", "xiso", "img", "dmg"]) {
            (FileGlyph::Brand(ICON_DISC), Some(ft.disc))
        } else if ext(&["plist", "arsc"]) {
            (FileGlyph::Brand(ICON_SETTINGS), Some(ft.settings))
        } else if ext(&["pdb", "dbg", "bin", "hex", "o", "obj"]) {
            // Debug info and raw machine code.
            (FileGlyph::Brand(ICON_HEX), Some(ft.hex))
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
    /// Floating dock bar: `0 14 36` in [`Tokens::shadow`].
    pub bar_shadow: BoxShadow,
    /// Popovers and drawers: a soft drop plus a 1px ring.
    pub popover_shadow: BoxShadow,
    pub popover_ring: BoxShadow,
    /// Sheets: `0 30 70`.
    pub sheet_shadow: BoxShadow,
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
    /// A removed line's code shown in place in the editor (Ask AI's change
    /// to keep or undo), not struck through: a soft red ink.
    pub removed_code: Hsla,
    /// New text shown beside what it replaces (find and replace's
    /// "debounce → debounce_ms"): a soft green ink.
    pub added_ink: Hsla,
    /// The cards Settings groups its rows in: a faint lift off the page on
    /// the dark theme, white on the light one.
    pub card_bg: Hsla,
    /// A selected card on a canvas (the Binary graph's selected block).
    pub selected_card_bg: Hsla,
    /// A plan's done step in its step bar.
    pub step_done: Hsla,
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
    /// Conflicts, and the yes / no of a flow's branches.
    pub orange: Hsla,
    /// What [`Tokens::veil`] tints with: white on a dark theme, black on a
    /// light one.
    pub veil_base: Hsla,
}

impl Tokens {
    /// One of the design's translucent overlays, `#ffffffNN` on the dark
    /// theme (black on the light one): hovers, fields, chips, tracks.
    pub fn veil(&self, alpha: u8) -> Hsla {
        with_alpha(self.veil_base, if self.dark { alpha } else { light_veil(alpha) })
    }

    /// A drop shadow `0 y blur` in black at `alpha` (`#000000NN`); the light
    /// frames draw it at about 0.3 of that (`#00000080` → `#00000027`).
    pub fn drop_shadow(&self, y: f32, blur: f32, alpha: u8) -> BoxShadow {
        let alpha = if self.dark { alpha } else { scale_alpha(alpha, 0.305) };
        shadow(0., y, blur, with_alpha(hex(0x000000), alpha))
    }

    /// A sunken fill in black at `alpha` (`#000000NN`): fields on a card,
    /// a popup's footer. The light frames draw it at a fifth
    /// (`#00000040` → `#0000000d`).
    pub fn shade(&self, alpha: u8) -> Hsla {
        with_alpha(hex(0x000000), if self.dark { alpha } else { scale_alpha(alpha, 0.2) })
    }
}

fn scale_alpha(alpha: u8, factor: f32) -> u8 {
    (f32::from(alpha) * factor).round() as u8
}

/// The black alpha the light frames use where the dark ones draw white at
/// `alpha`. Faint fills come out at about 0.7 (`#ffffff0d` → `#00000009`);
/// from `0x0f` up, where the same alphas serve as fills and as 1px lines
/// (the frames draw lines a little darker than fills), at 0.8.
fn light_veil(alpha: u8) -> u8 {
    scale_alpha(alpha, if alpha < 0x0f { 0.7 } else { 0.8 })
}

/// The light theme's ink hues and the design's vivid hue each one deepens.
/// The light frames draw text and icons in the ink, but tints (a hue at an
/// alpha) and a few solid marks (gutter bars, toggles, swatches) in the
/// vivid hue, as the dark frames do.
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

/// `color` as a solid mark or a tint draws it: a light theme's ink hue
/// becomes the vivid hue it deepens ([`LIGHT_INKS`]); anything else stays.
/// The dark theme's hues are vivid already.
pub fn vivid(color: Hsla) -> Hsla {
    // Greys (the veils, ink, surfaces) are never a hue: skip the lookup.
    if color.s == 0. {
        return color;
    }
    let rgba = color.to_rgb();
    let channel = |v: f32| u32::from((v.clamp(0., 1.) * 255.).round() as u8);
    let value = (channel(rgba.r) << 16) | (channel(rgba.g) << 8) | channel(rgba.b);
    match LIGHT_INKS.iter().find(|(ink, _)| *ink == value) {
        Some((_, bright)) => Hsla { a: color.a, ..hex(*bright) },
        None => color,
    }
}

/// `color` at the design's alpha byte: `#30d15814` is
/// `with_alpha(t.green, 0x14)`. A light theme's ink hue tints with its
/// vivid hue, as the light frames do ([`vivid`]).
pub fn with_alpha(color: Hsla, alpha: u8) -> Hsla {
    Hsla { a: f32::from(alpha) / 255., ..vivid(color) }
}

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn hexa(value: u32) -> Hsla {
    rgba(value).into()
}

/// A drop shadow `x y blur` in `color`, as the design's CSS writes them.
fn shadow(x: f32, y: f32, blur: f32, color: Hsla) -> BoxShadow {
    BoxShadow { color, offset: point(px(x), px(y)), blur_radius: px(blur), spread_radius: px(0.), inset: false }
}

/// A 1px ring around a surface (`0 0 0 1px`).
fn ring(color: Hsla) -> BoxShadow {
    BoxShadow { spread_radius: px(1.), ..shadow(0., 0., 0., color) }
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
            bar_shadow: shadow(0., 8., 20., hexa(0x00000080)),
            popover_shadow: shadow(0., 14., 36., hexa(0x000000b0)),
            popover_ring: ring(hexa(0x00000000)),
            sheet_shadow: shadow(0., 24., 60., hexa(0x00000080)),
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
                exe: hex(0xe64a19),
                dll: hex(0x42a5f5),
                android: hex(0x8bc34a),
                hex: hex(0x26a69a),
                zip: hex(0xafb42b),
                settings: hex(0x42a5f5),
                javaclass: hex(0x1e88e5),
                console: hex(0xff7043),
                disc: hex(0xb0bec5),
                webassembly: hex(0x7c4dff),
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
                register: hex(0xe5b4e8),
                immediate: hex(0xf2a97e),
                branch: hex(0xc7a6f5),
                address: hex(0x6e6e78),
                address_selected: hex(0x8fb8e8),
                address_paused: hex(0xe8d9a0),
                byte_related: hex(0xc9ddf5),
                literal: hex(0xb5d99c),
            },
            flame: FlameTokens {
                system: hex(0x5a5a5e),
                hot: red,
                palette: [hex(0x3f8f8a), hex(0x4f6fc4), hex(0xb8934a), hex(0x4f9a6e), hex(0x8a5ab8)],
                text: chrome_bg,
            },
            flow: FlowTokens {
                // The node editor's design (135464).
                canvas_bg: panel_bg,
                chrome_bg,
                grid_minor: hexa(0xffffff06),
                grid_major: hexa(0xffffff0d),
                node_bg: hex(0x2a2a2d),
                node_bg_selected: hex(0x30323a),
                node_border: hexa(0xffffff1f),
                node_shadow: shadow(0., 6., 16., hexa(0x00000070)),
                chip_bg: hexa(0x00000040),
                tool_chip_bg: hexa(0xffffff0f),
                head_agent: hexa(0xff648229),
                head_control: hexa(0xbf5af229),
                head_tool: hexa(0x409cff29),
                head_trigger: hexa(0x30d15829),
                head_output: hexa(0xffd60a29),
                icon_control: purple,
                icon_tool: blue,
                icon_trigger: green,
                icon_output: yellow,
                exec: hex(0xd6d6db),
                delegate: pink,
                data: blue,
                talk: purple,
                pin_text: hex(0x64d2ff),
                pin_files: hex(0xa8db5a),
                pin_yesno: hex(0xff9f0a),
                pin_list: hex(0xb4a1ff),
                ask: hex(0xaeaeb2),
                wire_yes: green,
                wire_no: red,
                ai: purple,
                grey: hex(0x8e8e93),
                port_fill: chrome_bg,
                selection: blue,
                marquee_fill: hexa(0x409cff1a),
                pill_bg: panel_bg,
                pill_border: hexa(0xaeaeb280),
                legend_bg: hexa(0x1c1c1eeb),
                legend_border: hexa(0xffffff14),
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
            removed_code: hex(0xe08a85),
            added_ink: hex(0x9be9a8),
            card_bg: hexa(0xffffff07),
            selected_card_bg: hex(0x26324a),
            step_done: hex(0xaeaeb2),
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
            orange: hex(0xff9f0a),
            veil_base: hex(0xffffff),
        }
    }

    /// The light palette of the design's light frames (169979 Code view,
    /// 170655 Agents tab, 171813 Settings › Appearance, 171155 Flow
    /// editor): white panes on a pale grey chrome, ink hues deep enough to
    /// read on white. Tints and solid marks keep the vivid hues ([`vivid`]).
    pub fn light() -> Self {
        let red = hex(0xd70015);
        let yellow = hex(0xa05a00);
        let green = hex(0x1e8e3e);
        let blue = hex(0x0a6cdb);
        let pink = hex(0xd42a55);
        let teal = hex(0x0f8c88);
        let indigo = hex(0x5856d6);
        let purple = hex(0x8e3cc4);
        let orange = hex(0xc46a00);
        let text = hex(0x1d1d1f);
        let chrome_bg = hex(0xf3f3f5);
        let panel_bg = hex(0xffffff);
        let raised_bg = hex(0xffffff);
        let dark = Self::dark();
        Self {
            id: ThemeId::Light,
            dark: false,
            window_bg: chrome_bg,
            panel_bg,
            raised_bg,
            hover_bg: hexa(0x00000009),
            border: hexa(0x00000012),
            border_strong: hexa(0x0000001c),
            glass_bg: raised_bg,
            glass_border: hexa(0x0000001c),
            shadow: hexa(0x00000027),
            scrim: hexa(0x00000033),
            popover_bg: raised_bg,
            sheet_bg: panel_bg,
            bar_shadow: shadow(0., 8., 20., hexa(0x00000027)),
            popover_shadow: shadow(0., 14., 36., hexa(0x00000036)),
            sheet_shadow: shadow(0., 24., 60., hexa(0x00000027)),
            nest_card_shadow: shadow(0., 6., 16., hexa(0x00000022)),
            agent_stack_bg: hexa(0x00000009),
            agent_stack_ring: chrome_bg,
            text,
            text_secondary: hex(0x48484d),
            text_muted: hex(0x6e6e73),
            line_number: hex(0xa1a1a6),
            accent: blue,
            accent_tint: hexa(0x409cff24),
            accent_border: hexa(0x409cff80),
            link: blue,
            primary: text,
            on_primary: hex(0xffffff),
            danger: red,
            warning: yellow,
            status_done: green,
            well_bg: hexa(0x0000000f),
            pill_bg: hexa(0x0000000e),
            git_added: green,
            // The frames keep the dark theme's "M" amber.
            git_modified: hex(0xe5c07b),
            git_deleted: red,
            git_conflict: orange,
            // Brand colours stay; only Markdown's blue deepens.
            filetype: FileTypeColors { markdown: blue, ..dark.filetype.clone() },
            syntax: SyntaxTokens {
                keyword: hex(0x3f51d6),
                number: hex(0xb8541f),
                string: hex(0x2f7a2e),
                comment: hex(0x6e7781),
                type_: hex(0x0e8a7e),
                function: hex(0x9a6700),
                constant: hex(0xb8541f),
                punctuation: text,
                tag: hex(0x3f51d6),
                attribute: hex(0x0e8a7e),
                title: text,
                register: hex(0x9c3d9e),
                immediate: hex(0xb8541f),
                branch: hex(0x7a3fc4),
                address: hex(0x8a8a93),
                address_selected: hex(0x2f6fbf),
                address_paused: hex(0x8a6a00),
                byte_related: hex(0x1f4f8f),
                literal: hex(0x3d7a2a),
            },
            flame: FlameTokens {
                system: hex(0xaeaeb2),
                hot: red,
                palette: [hex(0x7fc4bf), hex(0x8fa6e6), hex(0xe0c07a), hex(0x8fcf9f), hex(0xc39fe6)],
                text,
            },
            flow: FlowTokens {
                canvas_bg: panel_bg,
                chrome_bg,
                grid_minor: hexa(0x00000005),
                grid_major: hexa(0x00000009),
                node_bg: panel_bg,
                node_bg_selected: hex(0xeef4ff),
                node_border: hexa(0x0000001c),
                node_shadow: shadow(0., 6., 16., hexa(0x00000022)),
                chip_bg: hexa(0x0000000d),
                tool_chip_bg: hexa(0x0000000b),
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
                pin_text: hex(0x0a84c6),
                pin_files: hex(0x4c8c0e),
                pin_yesno: orange,
                pin_list: hex(0x6e56cf),
                ask: hex(0x8e8e93),
                wire_yes: green,
                wire_no: red,
                ai: purple,
                grey: hex(0xaeaeb2),
                port_fill: panel_bg,
                selection: blue,
                marquee_fill: hexa(0x409cff1a),
                pill_bg: panel_bg,
                pill_border: hexa(0x8e8e9380),
                legend_bg: hexa(0xf3f3f5eb),
                legend_border: hexa(0x00000012),
                badge_bg: hexa(0x00000012),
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
            terminal_selection: hexa(0x409cff40),
            flock_tile: text,
            flock_mark: chrome_bg,
            chrome_bg,
            hairline: hex(0xd9d9de),
            input_bg: hex(0xffffff),
            tooltip_bg: hex(0x3a3a3c),
            mark_bg: hex(0xf2f2f2),
            text_faint: hex(0xa1a1a6),
            code_text: text,
            removed_text: hex(0x8a3b35),
            removed_code: hex(0xb3443c),
            added_ink: hex(0x1a7f37),
            card_bg: panel_bg,
            selected_card_bg: hex(0xe3eefc),
            step_done: hex(0x8e8e93),
            error_text: hex(0xb3261e),
            struck_text: hex(0x9a6a6a),
            warning_surface: hex(0xfbf1cf),
            error_surface: hex(0xfce8e6),
            // The frames keep the dark wine on the vivid pink flag.
            flag_ink: hex(0x3a0a1a),
            red,
            yellow,
            green,
            blue,
            pink,
            teal,
            indigo,
            purple,
            orange,
            veil_base: hex(0x000000),
            ..dark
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
    format!("#{:02x}{:02x}{:02x}{:02x}", channel(rgba.r), channel(rgba.g), channel(rgba.b), channel(rgba.a))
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
/// window is opaque, and so is everything on it: panes, and the floating
/// surfaces (popovers, bars, sheets), which are opaque cards in this design.
fn tokens_for(id: ThemeId) -> Tokens {
    let mut tokens = id.tokens();
    for fill in [&mut tokens.window_bg, &mut tokens.panel_bg, &mut tokens.glass_bg, &mut tokens.popover_bg, &mut tokens.sheet_bg] {
        fill.a = 1.;
    }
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

    /// Its colour in a dark or a light theme: the light one is the light
    /// theme's ink of the same hue, so its tints come out vivid ([`vivid`]).
    pub fn color(self, dark: bool) -> Hsla {
        hex(match (self, dark) {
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

    /// Its swatch in Settings › Appearance: the vivid hue in both themes
    /// (the light frame's graphite is a lighter grey).
    pub fn swatch(self, dark: bool) -> Hsla {
        match (self, dark) {
            (Accent::Graphite, false) => hex(0xaeaeb2),
            _ => vivid(self.color(dark)),
        }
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
            tokens.accent_tint = with_alpha(color, 0x24);
            tokens.accent_border = with_alpha(color, 0x80);
            tokens.link = color;
            tokens.blue = color;
        }
        if !self.code_font.trim().is_empty() {
            tokens.mono_font = self.code_font.trim().to_owned().into();
        }
        let size = if self.code_size.is_finite() && self.code_size > 0. { self.code_size.clamp(8., 32.) } else { 12.5 };
        let line_height = if self.line_height.is_finite() && self.line_height > 0. { self.line_height.clamp(1., 3.) } else { 1.6 };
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
    TooltipDefaults::new().with_show_delay(TOOLTIP_DELAY).with_grace_period(TOOLTIP_GRACE).install(cx);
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
    fn every_light_hue_tints_with_its_vivid_hue() {
        let light = Tokens::light();
        let dark = Tokens::dark();
        let pairs = [
            (light.red, dark.red),
            (light.yellow, dark.yellow),
            (light.green, dark.green),
            (light.blue, dark.blue),
            (light.pink, dark.pink),
            (light.teal, dark.teal),
            (light.indigo, dark.indigo),
            (light.purple, dark.purple),
            (light.orange, dark.orange),
            (light.flow.pin_text, dark.flow.pin_text),
            (light.flow.pin_files, dark.flow.pin_files),
            (light.flow.pin_list, dark.flow.pin_list),
        ];
        for (ink, bright) in pairs {
            assert_ne!(rgba_hex(ink), rgba_hex(bright), "the light ink is deeper than the vivid hue");
            assert_eq!(rgba_hex(with_alpha(ink, 0x14)), rgba_hex(with_alpha(bright, 0x14)));
            assert_eq!(rgba_hex(vivid(ink)), rgba_hex(bright));
        }
        // The design's added-line tint on the light theme (169979, L41).
        assert_eq!(rgba_hex(with_alpha(light.green, 0x14)), 0x30d15814);
    }

    #[test]
    fn vivid_leaves_dark_hues_and_greys_alone() {
        let dark = Tokens::dark();
        for color in [dark.blue, dark.pink, dark.text, dark.panel_bg, hex(0x000000), hex(0xffffff)] {
            assert_eq!(rgba_hex(vivid(color)), rgba_hex(color));
        }
        assert_eq!(rgba_hex(with_alpha(dark.blue, 0x29)), 0x409cff29);
    }

    #[test]
    fn light_veils_fall_between_the_frames_fills_and_lines() {
        // White at the dark alpha → black at the light frames' fill and
        // line alphas (169979, 170655, 171813, 171155).
        let pairs: [(u8, u8, u8); 6] =
            [(0x0f, 0x0b, 0x0e), (0x12, 0x0c, 0x10), (0x14, 0x0e, 0x12), (0x1a, 0x12, 0x17), (0x1f, 0x15, 0x1c), (0x24, 0x19, 0x20)];
        let light = Tokens::light();
        for (dark, fill, line) in pairs {
            let alpha = (light.veil(dark).a * 255.).round() as u8;
            assert!((fill..=line).contains(&alpha), "veil({dark:#x}) = {alpha:#x}, not within {fill:#x}..={line:#x}");
        }
        for (dark, fill) in [(0x0a, 0x07), (0x0d, 0x09)] {
            assert_eq!((light.veil(dark).a * 255.).round() as u8, fill);
        }
        assert_eq!(rgba_hex(light.veil(0x14)) >> 8, 0x000000);
    }

    #[test]
    fn dark_veils_shades_and_shadows_are_the_design_values() {
        let dark = Tokens::dark();
        assert_eq!(rgba_hex(dark.veil(0x14)), 0xffffff14);
        assert_eq!(rgba_hex(dark.shade(0x4d)), 0x0000004d);
        assert_eq!(rgba_hex(dark.drop_shadow(24., 60., 0x80).color), 0x00000080);
    }

    #[test]
    fn light_shades_and_shadows_follow_the_frames() {
        let light = Tokens::light();
        assert_eq!(rgba_hex(light.drop_shadow(24., 60., 0x80).color), 0x00000027);
        assert_eq!(rgba_hex(light.drop_shadow(6., 16., 0x70).color), 0x00000022);
        assert_eq!(rgba_hex(light.shade(0x40)), 0x0000000d);
        assert_eq!(rgba_hex(light.shade(0x4d)), 0x0000000f);
    }

    #[test]
    fn accent_swatches_are_vivid_in_both_themes() {
        for accent in Accent::ALL {
            assert_eq!(rgba_hex(accent.swatch(false)) == rgba_hex(accent.swatch(true)), accent != Accent::Graphite);
        }
        // A light accent's selection tint is the vivid hue's.
        assert_eq!(rgba_hex(with_alpha(Accent::Blue.color(false), 0x24)), 0x409cff24);
    }
}
