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
];
