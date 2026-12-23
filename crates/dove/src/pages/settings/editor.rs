//! Settings › Editor (frame "Dove IDE · Settings · Editor"): typing, what
//! the editor shows, the change markers and suggestions, and the old
//! sheet's Toolchains page: every language's server and what builds do.
//! The file pane reads them through `panes::file::prefs`.

mod controls;
pub(crate) mod languages;

use gpui_kit::assets::IconName;

use crate::settings::registry::{Choice, Control, Def, Page, PageDef, Setting};

pub const PAGE: PageDef = PageDef {
    id: Page::Editor,
    title: "Editor",
    subtitle: "Typing, what the editor shows, the change markers, and suggestions.",
    icon: IconName::Braces,
    settings: SETTINGS,
};

const WRAP: &[Choice] = &[
    Choice::new(Def::Str("off"), "Off").desc("Long lines run on; scroll sideways to read them."),
    Choice::new(Def::Str("edge"), "At the edge").desc("Long lines continue on the next row, at the editor's right edge."),
];

const LINE_NUMBERS: &[Choice] =
    &[Choice::new(Def::Str("on"), "On"), Choice::new(Def::Str("relative"), "Relative"), Choice::new(Def::Str("off"), "Off")];

const WHITESPACE: &[Choice] = &[
    Choice::new(Def::Str("none"), "Never").desc("Spaces and tabs stay invisible."),
    Choice::new(Def::Str("selection"), "In selections").desc("A dot for each space and an arrow for each tab you select."),
    Choice::new(Def::Str("all"), "Always").desc("Every space and tab is marked."),
];

const VIM_CLIPBOARD: &[Choice] = &[
    Choice::new(Def::Str("system"), "System").desc("Mirror yanks and puts with the OS system clipboard."),
    Choice::new(Def::Str("unnamed"), "Unnamed").desc("Keep yanks in internal Vim registers unless + or * is named."),
];

fn never(_: &gpui_kit::App) -> bool {
    false
}

pub const LANGUAGE_SERVERS_ID: &str = "editor.language_servers";

pub const SETTINGS: &[Setting] = &[
    Setting::new(
        "editor.tab_size",
        Page::Editor,
        "Typing",
        "Tab size",
        Def::Int(4),
        Control::Number { min: 1., max: 16., step: 1., unit: "spaces" },
    )
    .words("indent indentation width editorconfig")
    .project()
    .marker(controls::tab_size_marker)
    .project_row(controls::tab_size_project_row),
    Setting::new("editor.insert_spaces", Page::Editor, "Typing", "Insert spaces when pressing Tab", Def::Bool(true), Control::Toggle)
        .words("indent tabs soft tabs")
        .project(),
    Setting::new("editor.format_on_save", Page::Editor, "Typing", "Format when saving", Def::Bool(false), Control::Toggle)
        .desc("Uses rustfmt, prettier, or the project's formatter.")
        .words("format formatter save rustfmt prettier")
        .legacy("/format_on_save")
        .project(),
    Setting::new("editor.close_brackets", Page::Editor, "Typing", "Close brackets and quotes", Def::Bool(true), Control::Toggle)
        .words("auto close pair parentheses")
        .project(),
    Setting::new("editor.wrap", Page::Editor, "Typing", "Wrap long lines", Def::Str("off"), Control::Select(WRAP))
        .words("soft wrap word wrap")
        .project(),
    Setting::new("editor.line_numbers", Page::Editor, "Showing", "Line numbers", Def::Str("on"), Control::Segmented(LINE_NUMBERS))
        .words("gutter relative"),
    Setting::new("editor.minimap", Page::Editor, "Showing", "Minimap", Def::Bool(false), Control::Toggle)
        .desc("A small overview of the file next to the scrollbar.")
        .words("overview map"),
    Setting::new("editor.indent_guides", Page::Editor, "Showing", "Indent guides", Def::Bool(false), Control::Toggle)
        .words("indentation lines guides"),
    Setting::new("editor.whitespace", Page::Editor, "Showing", "Show spaces and tabs", Def::Str("selection"), Control::Select(WHITESPACE))
        .words("whitespace invisible characters dots"),
    Setting::new(
        "editor.git_gutter",
        Page::Editor,
        "Change markers in the gutter",
        "Show changes next to line numbers",
        Def::Bool(true),
        Control::Toggle,
    )
    .desc("Added, changed, and deleted lines, and which agent made them.")
    .words("git gutter diff markers"),
    Setting::new(
        "editor.gutter_delay",
        Page::Editor,
        "Change markers in the gutter",
        "Refresh delay",
        Def::Int(150),
        Control::Number { min: 0., max: 2_000., step: 50., unit: "ms" },
    )
    .desc("How long after you stop typing before markers update.")
    .words("debounce git gutter markers")
    .project(),
    Setting::new(
        "editor.gutter_on_save",
        Page::Editor,
        "Change markers in the gutter",
        "Only refresh when saving",
        Def::Bool(false),
        Control::Toggle,
    )
    .words("git gutter markers save")
    .project(),
    Setting::new("editor.complete_as_you_type", Page::Editor, "Suggestions", "Complete as I type", Def::Bool(true), Control::Toggle)
        .desc("Names from the language server.")
        .words("completion autocomplete intellisense"),
    Setting::new("editor.ai_suggestions", Page::Editor, "Suggestions", "AI suggestions", Def::Bool(true), Control::Toggle)
        .desc("Grey text you accept with Tab.")
        .words("inline completion ghost text copilot"),
    Setting::new(
        "editor.suggest_delay",
        Page::Editor,
        "Suggestions",
        "Wait before suggesting",
        Def::Int(300),
        Control::Number { min: 0., max: 2_000., step: 50., unit: "ms" },
    )
    .words("delay debounce ai suggestion"),
    Setting::new(
        crate::lsp::suggest::OFF_IN,
        Page::Editor,
        "Suggestions",
        "AI suggestions off in",
        Def::Strs(&[]),
        Control::Chips { add: "Markdown, .env files" },
    )
    .desc("Languages by name, or files by pattern.")
    .words("ai suggestions off disable language files"),
    Setting::new(LANGUAGE_SERVERS_ID, Page::Editor, "Languages", "Language servers", Def::Null, Control::Block(controls::languages))
        .words("language server lsp rust-analyzer typescript python install update remove node runtime toolchain")
        .legacy("/language_servers"),
    Setting::new(
        "editor.open_problems_on_failure",
        Page::Editor,
        "Languages",
        "Show problems when a build fails",
        Def::Bool(true),
        Control::Toggle,
    )
    .desc("A failed build, check or test opens the problems at the first error. Focus stays where it was.")
    .words("build errors problems")
    .legacy("/open_problems_on_failure"),
    Setting::new(crate::vim::settings::VIM_ENABLED, Page::Editor, "Vim", "Enable Vim mode", Def::Bool(false), Control::Toggle)
        .desc("Modal editing with Normal, Insert, Visual, and Operator-pending modes. Customize mappings in keymap.jsonc.")
        .words("vim modal keymap normal visual insert neovim")
        .legacy("/vim/enabled")
        .on_change(crate::vim::settings::sync),
    Setting::new(
        crate::vim::settings::VIM_LEADER,
        Page::Editor,
        "Vim",
        "Leader key",
        Def::Str("<space>"),
        Control::Text { placeholder: "<space>" },
    )
    .desc("Key expanded for <leader> in Vim mappings (for example <space>, comma, or \\).")
    .words("vim leader space keymap")
    .legacy("/vim/leader")
    .on_change(crate::vim::settings::sync),
    Setting::new(
        crate::vim::settings::VIM_CLIPBOARD,
        Page::Editor,
        "Vim",
        "Clipboard",
        Def::Str("system"),
        Control::Segmented(VIM_CLIPBOARD),
    )
    .words("vim clipboard yank paste system unnamed unnamedplus")
    .legacy("/vim/clipboard")
    .on_change(crate::vim::settings::sync),
    Setting::new(
        crate::vim::settings::VIM_TIMEOUT_MS,
        Page::Editor,
        "Vim",
        "Mapping timeout",
        Def::Int(300),
        Control::Number { min: 50., max: 2_000., step: 50., unit: "ms" },
    )
    .desc("How long to wait for the next key in an ambiguous mapping (such as j k in Insert mode) before falling back.")
    .words("vim timeoutlen mapping chord delay")
    .legacy("/vim/timeout_ms")
    .on_change(crate::vim::settings::sync),
    Setting::new(crate::vim::settings::VIM_SMARTCASE, Page::Editor, "Vim", "Smart case search", Def::Bool(false), Control::Toggle)
        .desc("Match case-insensitively unless the search pattern contains an uppercase letter.")
        .words("vim search smartcase ignorecase")
        .legacy("/vim/smartcase")
        .on_change(crate::vim::settings::sync),
    Setting::new(
        crate::vim::settings::VIM_HIGHLIGHT_YANK_MS,
        Page::Editor,
        "Vim",
        "Highlight yanked text",
        Def::Int(300),
        Control::Number { min: 0., max: 2_000., step: 50., unit: "ms" },
    )
    .desc("Briefly flash yanked ranges in the editor (0 turns the flash off).")
    .words("vim yank highlight flash")
    .legacy("/vim/highlight_yank_ms")
    .on_change(crate::vim::settings::sync),
    Setting::new(
        crate::vim::settings::VIM_USE_REGEX_SEARCH,
        Page::Editor,
        "Vim",
        "Use regular expressions in search",
        Def::Bool(true),
        Control::Toggle,
    )
    .words("vim search regex regexp")
    .legacy("/vim/use_regex_search")
    .on_change(crate::vim::settings::sync),
    Setting::new(
        crate::vim::settings::VIM_RELATIVE_LINE_NUMBERS,
        Page::Editor,
        "Vim",
        "Relative line numbers in Vim mode",
        Def::Bool(false),
        Control::Toggle,
    )
    .desc("Show line distances relative to the cursor while Vim mode is enabled.")
    .words("vim relative line numbers gutter")
    .legacy("/vim/relative_line_numbers")
    .on_change(crate::vim::settings::sync),
    Setting::new(
        crate::vim::settings::VIM_SCROLLOFF,
        Page::Editor,
        "Vim",
        "Scroll offset",
        Def::Int(0),
        Control::Number { min: 0., max: 50., step: 1., unit: "lines" },
    )
    .desc("Minimum lines kept visible above and below the cursor when moving.")
    .words("vim scrolloff margin lines")
    .legacy("/vim/scrolloff")
    .on_change(crate::vim::settings::sync),
    // Structured `vim.map` object (also read from nested `"vim": { "map": { ... } }`), hidden from flat UI rows.
    Setting::new(crate::vim::settings::VIM_MAP, Page::Editor, "Vim", "Vim mappings", Def::Null, Control::Note(""))
        .when(never)
        .legacy("/vim/map")
        .on_change(crate::vim::settings::sync),
];
