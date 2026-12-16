//! Settings › Tools and MCP servers (frame "Dove IDE · Settings · Tools and
//! MCP servers"): the tool servers ([`crate::ai::mcp`]: on or off, sign in,
//! Manage, Add a server), the built-in Browser tool, and whether AI may use
//! servers' tools that only read and those that change things (the agent
//! runtime asks by them: `dove_agent::permissions`). Each change is written
//! to the runtime's config at once (`crate::ai::sync_agent_config`).

use gpui_kit::assets::IconName;

use crate::{
    ai::{ids, mcp, mcp_share, refresh_agent_state},
    settings::registry::{Choice, Control, Def, Hue, Page, PageDef, Setting},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Tools,
    title: "Tools and MCP servers",
    subtitle: "Tools give AI and agents extra abilities, like reading GitHub issues or querying a database.",
    icon: IconName::LayoutGrid,
    settings: SETTINGS,
};

const USE: &str = "When AI uses a tool";

const READ: &[Choice] = &[
    Choice::new(Def::Str("allow"), "Allow").desc("Runs without asking.").icon(IconName::Check, Hue::Green),
    Choice::new(Def::Str("ask"), "Ask").desc("AI waits for you and shows what it asks the tool.").icon(IconName::Eye, Hue::Yellow),
    Choice::new(Def::Str("deny"), "Never").desc("AI has to do without these tools.").icon(IconName::X, Hue::Red),
];

const CHANGE: &[Choice] = &[
    Choice::new(Def::Str("ask"), "Ask").desc("AI waits for you and shows what it asks the tool.").icon(IconName::Eye, Hue::Yellow),
    Choice::new(Def::Str("allow"), "Allow")
        .desc("Runs without asking. Its calls stay in the task's history.")
        .icon(IconName::Check, Hue::Green),
    Choice::new(Def::Str("deny"), "Never").desc("AI has to do without these tools.").icon(IconName::X, Hue::Red),
];

pub const SETTINGS: &[Setting] = &[
    Setting::new("tools.header", Page::Tools, "Connected", "Connected", Def::Null, Control::Header(mcp::header))
        .words("add a server browse servers mcp"),
    Setting::new("tools.servers", Page::Tools, "Connected", "Tool servers", Def::Null, Control::Block(mcp::rows))
        .words("mcp servers github postgres linear sign in"),
    Setting::new("tools.from_other_tools", Page::Tools, "Connected", "From your other tools", Def::Null, Control::Block(mcp_share::row))
        .words("import mcp servers claude code codex gemini cursor opencode copilot add")
        .when(mcp_share::offered),
    Setting::new(ids::BROWSER, Page::Tools, "Connected", "Browser", Def::Bool(true), Control::Toggle)
        .desc("Built in · open pages and take screenshots")
        .words("browser tool web screenshot")
        .icon(IconName::Globe)
        .on_change(refresh_agent_state),
    Setting::new(ids::TOOLS_READ, Page::Tools, USE, "Tools that only read", Def::Str("allow"), Control::Select(READ))
        .desc("Searching issues, reading a table.")
        .words("mcp approve read only")
        .on_change(refresh_agent_state),
    Setting::new(ids::TOOLS_CHANGE, Page::Tools, USE, "Tools that change things", Def::Str("ask"), Control::Select(CHANGE))
        .desc("Creating issues, writing to a database.")
        .words("mcp approve write change")
        .on_change(refresh_agent_state),
    Setting::new("tools.note", Page::Tools, USE, "", Def::Null, Control::Note("Each server can override these in Manage.")),
];
