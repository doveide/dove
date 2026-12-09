//! Settings › Terminal (frame "Dove IDE · Settings · Terminal"): the shell
//! and where it starts, the extra environment, how terminals look and
//! behave, and agents' terminals. `panes::terminal::prefs` reads them.

mod controls;

use gpui_kit::assets::IconName;

use crate::settings::registry::{Choice, Control, Def, Page, PageDef, Setting};

pub const PAGE: PageDef = PageDef {
    id: Page::Terminal,
    title: "Terminal",
    subtitle: "Your shell, how terminals look, and agents' terminals.",
    icon: IconName::Terminal,
    settings: SETTINGS,
};

const START_IN: &[Choice] = &[
    Choice::new(Def::Str("project"), "The project folder"),
    Choice::new(Def::Str("file"), "The open file's folder")
        .desc("The folder of the file you are editing; the project folder when none is open."),
    Choice::new(Def::Str("home"), "Your home folder"),
];

const CURSOR: &[Choice] =
    &[Choice::new(Def::Str("block"), "Block"), Choice::new(Def::Str("bar"), "Bar"), Choice::new(Def::Str("underline"), "Underline")];

const AGENTS_SHOW: &[Choice] = &[
    Choice::new(Def::Str("tabs"), "As tabs in the bottom panel").desc("Each command an agent keeps running opens a tab beside yours."),
    Choice::new(Def::Str("run"), "Only under Run").desc("They stay out of the bottom panel; Run lists them with their output."),
];

const AGENTS_KEEP: &[Choice] = &[
    Choice::new(Def::Str("10m"), "For 10 minutes"),
    Choice::new(Def::Str("1h"), "For 1 hour"),
    Choice::new(Def::Str("1d"), "For a day"),
    Choice::new(Def::Str("never"), "Until I close them"),
];

pub const SETTINGS: &[Setting] = &[
    Setting::new("terminal.shell", Page::Terminal, "Shell", "Shell", Def::Null, Control::Custom(controls::shell))
        .words("default shell bash zsh fish powershell pwsh cmd wsl git bash")
        .legacy("/terminal_shell"),
    Setting::new("terminal.start_in", Page::Terminal, "Shell", "Start in", Def::Str("project"), Control::Select(START_IN))
        .words("working directory folder cwd")
        .project(),
    Setting::new("terminal.env", Page::Terminal, "Shell", "Extra environment", Def::Strs(&[]), Control::Custom(controls::environment))
        .desc("Added to every terminal, yours and agents'.")
        .words("environment variables env path"),
    Setting::new("terminal.font", Page::Terminal, "Look", "Font", Def::Str(""), Control::Custom(controls::font))
        .words("font family monospace typeface"),
    Setting::new("terminal.cursor", Page::Terminal, "Look", "Cursor", Def::Str("block"), Control::Segmented(CURSOR))
        .words("caret block bar beam underline"),
    Setting::new(
        "terminal.scrollback",
        Page::Terminal,
        "Look",
        "Lines to keep",
        Def::Int(10_000),
        Control::Number { min: 100., max: 100_000., step: 1_000., unit: "" },
    )
    .desc("Older output is dropped.")
    .words("scrollback history buffer lines"),
    Setting::new("terminal.copy_on_select", Page::Terminal, "Behaviour", "Copy when selecting", Def::Bool(false), Control::Toggle)
        .words("clipboard selection copy"),
    Setting::new(
        "terminal.confirm_close",
        Page::Terminal,
        "Behaviour",
        "Ask before closing a terminal that is still running",
        Def::Bool(true),
        Control::Toggle,
    )
    .words("confirm close kill running process"),
    Setting::new(
        "terminal.open_links",
        Page::Terminal,
        "Behaviour",
        concat!("Open links with ", crate::actions::secondary_name!(), " + click"),
        Def::Bool(true),
        Control::Toggle,
    )
    .words("url hyperlink click browser"),
    Setting::new(
        "terminal.agents.show",
        Page::Terminal,
        "Agents' terminals",
        "Show agents' terminals",
        Def::Str("tabs"),
        Control::Select(AGENTS_SHOW),
    )
    .desc("You can always watch, and take over with one click.")
    .words("agent service bottom panel run tabs"),
    Setting::new(
        "terminal.agents.keep",
        Page::Terminal,
        "Agents' terminals",
        "Keep them after the task is done",
        Def::Str("1h"),
        Control::Select(AGENTS_KEEP),
    )
    .words("agent close tabs keep"),
];
