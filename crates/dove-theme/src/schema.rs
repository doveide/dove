//! Draft 2019-09 JSON Schema generation for Dove user theme files
//! (`<config>/dove/themes/*.json` and `*.jsonc`).

use serde_json::{Map, Value, json};

fn color_prop(desc: &str) -> Value {
    json!({
        "$ref": "#/$defs/color",
        "description": desc
    })
}

fn color_array_prop(len: usize, desc: &str) -> Value {
    json!({
        "type": "array",
        "minItems": len,
        "maxItems": len,
        "items": { "$ref": "#/$defs/color" },
        "description": desc
    })
}

/// Generate a complete Draft 2019-09 JSON Schema for Dove theme files.
pub fn theme_schema() -> Value {
    let mut syntax_props = Map::new();
    for (k, desc) in [
        ("keyword", "Keywords and control flow tokens."),
        ("number", "Numeric literals."),
        ("string", "String literals."),
        ("comment", "Comments and documentation comments."),
        ("type", "Type names and constructors."),
        ("function", "Function and method names."),
        ("constant", "Constants and booleans."),
        ("punctuation", "Punctuation and delimiters."),
        ("tag", "Markup tags."),
        ("attribute", "Attributes and annotations."),
        ("title", "Headings and titles."),
    ] {
        syntax_props.insert(k.to_owned(), color_prop(desc));
    }

    let mut filetype_props = Map::new();
    for k in ["rust", "toml", "markdown", "git", "c", "cpp", "go", "cmake", "python", "typescript", "zig"] {
        filetype_props.insert(k.to_owned(), color_prop(&format!("File-type icon color for {k}.")));
    }

    let mut flame_props = Map::new();
    flame_props.insert("system".to_owned(), color_prop("System/runtime flame graph frames."));
    flame_props.insert("hot".to_owned(), color_prop("Hottest self-time function frame."));
    flame_props.insert("palette".to_owned(), color_array_prop(5, "Five module/package bar hues."));
    flame_props.insert("text".to_owned(), color_prop("Label text on flame graph bars."));

    let mut flow_props = Map::new();
    for k in [
        "canvas_bg",
        "chrome_bg",
        "grid_minor",
        "grid_major",
        "node_bg",
        "node_bg_selected",
        "node_border",
        "node_shadow",
        "chip_bg",
        "tool_chip_bg",
        "head_agent",
        "head_control",
        "head_tool",
        "head_trigger",
        "head_output",
        "icon_control",
        "icon_tool",
        "icon_trigger",
        "icon_output",
        "exec",
        "delegate",
        "data",
        "talk",
        "pin_text",
        "pin_files",
        "pin_yesno",
        "pin_list",
        "ask",
        "wire_yes",
        "wire_no",
        "ai",
        "grey",
        "port_fill",
        "selection",
        "marquee_fill",
        "pill_bg",
        "pill_border",
        "legend_bg",
        "legend_border",
        "badge_bg",
        "running",
        "done",
        "failed",
        "queued",
    ] {
        flow_props.insert(k.to_owned(), color_prop(&format!("Flow editor token `{k}`.")));
    }

    let mut color_props = Map::new();
    for (k, desc) in [
        ("window_bg", "Window background behind every pane."),
        ("chrome_bg", "Top bar, sidebars, tab bars, and status bar."),
        ("panel_bg", "Main editor and pane body background."),
        ("raised_bg", "Raised surfaces: cards, popovers, inputs, active segments."),
        ("hover_bg", "Hovered rows and active tab fill."),
        ("border", "Default subtle hairline border."),
        ("border_strong", "Stronger border for inputs, popovers, and thumbs."),
        ("hairline", "1px divider between window regions."),
        ("input_bg", "Sunken text input background."),
        ("tooltip_bg", "Tooltip card fill."),
        ("popover_bg", "Popover and dropdown background."),
        ("sheet_bg", "Modal sheet background."),
        ("card_bg", "Settings card surface."),
        ("well_bg", "Sunken well background inside panes."),
        ("pill_bg", "Small counter and badge pill fill."),
        ("shadow", "Base drop shadow color."),
        ("scrim", "Dimming overlay behind sheets and modals."),
        ("agent_stack_bg", "Dock agent stack pill background."),
        ("agent_stack_ring", "Ring around agent icons in the stack."),
        ("warning_surface", "Warning banner fill over code."),
        ("error_surface", "Error card fill over code."),
        ("veil_base", "Base hue for translucent hover/border veils (#ffffff on dark, #000000 on light)."),
        ("text", "Primary foreground ink."),
        ("text_secondary", "Secondary foreground ink."),
        ("text_muted", "Muted labels, metadata, and secondary hints."),
        ("text_faint", "Faintest ink for paths, subtle hints, and line numbers."),
        ("line_number", "Editor gutter line numbers."),
        ("code_text", "Default code and terminal foreground ink."),
        ("removed_text", "Removed diff line text."),
        ("removed_code", "Inline removed code text."),
        ("added_ink", "Added replacement text ink."),
        ("step_done", "Completed step ink in plan bars."),
        ("error_text", "Inline error text ink."),
        ("struck_text", "Struck-through removed agent edit text."),
        ("flag_ink", "Text ink on filled agent role flags."),
        ("accent", "Primary focus ring, caret, and selection accent."),
        ("accent_tint", "Selected row tint."),
        ("accent_border", "Selected row border."),
        ("link", "Hyperlink and info foreground."),
        ("primary", "Primary filled button background."),
        ("on_primary", "Foreground text on primary filled buttons."),
        ("danger", "Destructive action and error hue."),
        ("warning", "Warning status hue."),
        ("status_done", "Completed/passed status hue."),
        ("red", "Semantic red (failures, deletes, stops)."),
        ("yellow", "Semantic yellow (warnings, needs attention)."),
        ("green", "Semantic green (passed, added, done)."),
        ("blue", "Semantic blue (selection, links, active)."),
        ("pink", "Semantic pink (Worker agent and edits)."),
        ("teal", "Semantic teal (Reviewer agent)."),
        ("indigo", "Semantic indigo (Tester agent)."),
        ("purple", "Semantic purple (AI highlights)."),
        ("orange", "Semantic orange (conflicts, flow branches)."),
        ("git_added", "Git added file/line indicator."),
        ("git_modified", "Git modified file/line indicator."),
        ("git_deleted", "Git deleted file/line indicator."),
        ("git_conflict", "Git conflict indicator."),
        ("mark_bg", "Dove brand mark tile fill."),
        ("flock_tile", "Flock mark tile fill."),
        ("flock_mark", "Flock mark foreground."),
        ("terminal_selection", "Terminal text selection highlight."),
    ] {
        color_props.insert(k.to_owned(), color_prop(desc));
    }
    color_props.insert("avatars".to_owned(), color_array_prop(8, "Eight project avatar tile colors."));
    color_props.insert("terminal_ansi".to_owned(), color_array_prop(16, "16 ANSI terminal palette colors (0..15)."));
    color_props.insert("syntax".to_owned(), json!({ "type": "object", "properties": syntax_props.clone() }));
    color_props.insert("filetype".to_owned(), json!({ "type": "object", "properties": filetype_props.clone() }));
    color_props.insert("flame".to_owned(), json!({ "type": "object", "properties": flame_props.clone() }));
    color_props.insert("flow".to_owned(), json!({ "type": "object", "properties": flow_props.clone() }));

    let metrics_schema = json!({
        "type": "object",
        "description": "Optional layout radii and typography metrics overrides.",
        "properties": {
            "radius_pane": { "type": "number", "minimum": 0 },
            "radius_control": { "type": "number", "minimum": 0 },
            "radius_sheet": { "type": "number", "minimum": 0 },
            "radius_bar": { "type": "number", "minimum": 0 },
            "radius_popover": { "type": "number", "minimum": 0 },
            "pane_gap": { "type": "number", "minimum": 0 },
            "ui_font": { "type": "string" },
            "mono_font": { "type": "string" },
            "ui_size": { "type": "number", "minimum": 8, "maximum": 32 },
            "mono_size": { "type": "number", "minimum": 8, "maximum": 32 },
            "row_size": { "type": "number", "minimum": 8, "maximum": 32 },
            "status_size": { "type": "number", "minimum": 8, "maximum": 32 },
            "editor_line_height": { "type": "number", "minimum": 10, "maximum": 64 },
            "line_number_size": { "type": "number", "minimum": 8, "maximum": 32 },
            "chip_size": { "type": "number", "minimum": 8, "maximum": 24 },
            "terminal_line_height": { "type": "number", "minimum": 1.0, "maximum": 3.0 },
            "compact": { "type": "boolean" }
        }
    });

    let theme_def = json!({
        "type": "object",
        "properties": {
            "$schema": { "type": "string" },
            "name": { "type": "string", "minLength": 1, "description": "Display name of the theme." },
            "id": { "type": "string", "description": "Optional stable kebab-case identifier (defaults to slugified name)." },
            "author": { "type": "string", "description": "Optional theme author." },
            "description": { "type": "string", "description": "Optional short description shown in pickers." },
            "appearance": {
                "type": "string",
                "enum": ["dark", "light"],
                "default": "dark",
                "description": "Base appearance whose built-in palette supplies defaults for omitted tokens."
            },
            "vars": {
                "type": "object",
                "description": "Reusable named color variables referenced anywhere via \"$name\" or \"var(name)\".",
                "additionalProperties": { "$ref": "#/$defs/color" }
            },
            "colors": {
                "type": "object",
                "description": "Partial or complete semantic color overrides refined over the base appearance.",
                "properties": color_props
            },
            "syntax": {
                "type": "object",
                "description": "Shorthand syntax highlighting overrides (same as colors.syntax).",
                "properties": syntax_props
            },
            "filetype": {
                "type": "object",
                "description": "Shorthand file-type icon color overrides (same as colors.filetype).",
                "properties": filetype_props
            },
            "flame": {
                "type": "object",
                "description": "Shorthand flame graph overrides (same as colors.flame).",
                "properties": flame_props
            },
            "flow": {
                "type": "object",
                "description": "Shorthand flow editor overrides (same as colors.flow).",
                "properties": flow_props
            },
            "terminal": {
                "type": "object",
                "description": "Shorthand terminal palette overrides.",
                "properties": {
                    "ansi": color_array_prop(16, "16 ANSI terminal colors."),
                    "selection": color_prop("Terminal selection highlight color.")
                }
            },
            "metrics": metrics_schema
        }
    });

    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "title": "Dove theme file",
        "description": "Data-driven Dove theme definition (JSON or JSONC). Any omitted color token inherits cleanly from the built-in dark or light palette.",
        "type": "object",
        "$defs": {
            "color": {
                "type": "string",
                "pattern": "^(#[0-9a-fA-F]{3,8}|\\$[A-Za-z0-9_.-]+|var\\([A-Za-z0-9_.-]+\\))$",
                "description": "Hex color (#RGB, #RGBA, #RRGGBB, #RRGGBBAA) or palette variable ($name or var(name))."
            },
            "theme": theme_def
        },
        "allOf": [
            { "$ref": "#/$defs/theme" }
        ],
        "properties": {
            "themes": {
                "type": "array",
                "description": "Optional theme family bundle containing multiple theme definitions.",
                "items": { "$ref": "#/$defs/theme" }
            }
        }
    })
}
