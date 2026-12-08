//! The settings sheet: a glass window over a scrim with a sidebar of pages
//! (Appearance, Navigation, Desktop dock, Toolchains, Providers, Models &
//! roles, Guards, Live Share, MCP servers) and cards of settings rows.
//!
//! Every row here changes something real. A change is written straight to
//! `settings.json` (load, modify, save), applied live where it can be (theme,
//! pace) and announced with [`SettingsSheetEvent::Changed`] so the workspace
//! can pick up the rest (it installs the caret, scroll and typing motion).
//!
//! The MCP servers page shows the servers the [`AgentStore`] imported from
//! the configs of Flock and the other tools on this machine (one row per
//! server, with the tools whose configs declare it), formatted once each time
//! the store changes. A server's Edit asks the workspace to open its config
//! with [`SettingsSheetEvent::OpenFile`].
//!
//! The sheet is an overlay: render the entity over the workspace at all
//! times. It draws nothing while hidden and animates its own entrance and
//! exit, so callers only call [`SettingsSheet::show`] and
//! [`SettingsSheet::hide`].
//!
//! Providers and Models & roles are pages of their own entities
//! ([`ProvidersPage`], [`ModelsPage`]) drawn in the content column under
//! the sheet's header; their data is read when the page opens. Desktop dock
//! is the dock's own page entity ([`DesktopDockPage`]).

pub(crate) mod flock_flows;
mod guards;
mod language_servers;
pub(crate) mod login;
mod models;
pub(crate) mod providers;
mod surface;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use dove_agent::McpStatus;
use dove_agents::{
    AgentInfo,
    mcp::{McpScope, McpServer, McpTransport},
    native::{self, McpServerAuth},
};

use crate::{
    agents::{AgentStore, AgentStoreEvent},
    chrome::agent_stack::agent_logo,
    desktop_dock::DesktopDockPage,
    lean, lsp, motion,
    panes::{PaneDeps, file_icon, home_relative},
    settings::{self, DockLabels, Material, NestMode, Pace, Settings, ShareNetwork},
    theme::{Tokens, tokens},
    toolchains::{self, Toolchain},
    first_run::{
        KEY_LABELS,
        keymap::{self, Keymap},
        theme_choice::{ThemeChoice, apply_theme},
    },
};

use self::{
    guards::GuardsPage,
    login::{Bridge, LoginEvent},
    models::{ModelsPage, ModelsPageEvent},
    language_servers::LanguageServersPage,
    providers::ProvidersPage,
};

/// A page of the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    Appearance,
    Navigation,
    DesktopDock,
    Toolchains,
    Providers,
    Models,
    Guards,
    LiveShare,
    Mcp,
}

const PAGE_COUNT: usize = 9;

impl SettingsPage {
    const ALL: [SettingsPage; PAGE_COUNT] = [
        SettingsPage::Appearance,
        SettingsPage::Navigation,
        SettingsPage::DesktopDock,
        SettingsPage::Toolchains,
        SettingsPage::Providers,
        SettingsPage::Models,
        SettingsPage::Guards,
        SettingsPage::LiveShare,
        SettingsPage::Mcp,
    ];

    fn index(self) -> usize {
        self as usize
    }

    /// The page below (`down`) or above this one in the list; the first and
    /// the last stay where they are.
    fn neighbour(self, down: bool) -> SettingsPage {
        let index = if down { (self.index() + 1).min(PAGE_COUNT - 1) } else { self.index().saturating_sub(1) };
        Self::ALL[index]
    }

    fn title(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "Appearance",
            SettingsPage::Navigation => "Navigation",
            SettingsPage::DesktopDock if !crate::desktop_dock::platform::supported() => "Notifications",
            SettingsPage::DesktopDock => "Desktop dock",
            SettingsPage::Toolchains => "Toolchains",
            SettingsPage::Providers => "Providers",
            SettingsPage::Models => "Models & roles",
            SettingsPage::Guards => "Guards",
            SettingsPage::LiveShare => "Live Share",
            SettingsPage::Mcp => "MCP servers",
        }
    }

    fn description(self) -> &'static str {
        match self {
            SettingsPage::Appearance => {
                "How dove looks: its theme, what the window is made of and how it moves."
            }
            SettingsPage::Navigation => "How you move between blocks, files and workspaces.",
            SettingsPage::DesktopDock if !crate::desktop_dock::platform::supported() => {
                "Notifications when an agent needs you, finishes or fails while Dove is in the background."
            }
            SettingsPage::DesktopDock => {
                "When Dove is minimized, a small dock stays on your desktop with live agents, progress and \
                 anything that needs you."
            }
            SettingsPage::Toolchains => {
                "Compilers, build tools, language servers and debuggers found on this machine."
            }
            SettingsPage::Providers => {
                "Where Flock gets its models. Sign in with a plan you already pay for, or add an API key. \
                 Every Flock agent shares these logins."
            }
            SettingsPage::Models => "Which model each Flock agent runs on. The lead is the agent you talk to.",
            SettingsPage::Guards => {
                "What watches the agents as they work, and steps in before a mistake runs: built-in packs and \
                 your guard files."
            }
            SettingsPage::LiveShare => {
                "Work with teammates on one repository: each of you sees what the others change, and your agents \
                 coordinate before changing the same lines."
            }
            SettingsPage::Mcp => "The MCP servers set up for Flock and the other coding tools on this machine.",
        }
    }

    fn icon(self) -> IconName {
        match self {
            SettingsPage::Appearance => IconName::Palette,
            SettingsPage::Navigation => IconName::Navigation,
            SettingsPage::DesktopDock if !crate::desktop_dock::platform::supported() => IconName::Bell,
            SettingsPage::DesktopDock => IconName::PictureInPicture2,
            SettingsPage::Toolchains => IconName::Wrench,
            SettingsPage::Providers => IconName::Lock,
            SettingsPage::Models => IconName::Layers,
            SettingsPage::Guards => IconName::ShieldCheck,
            SettingsPage::LiveShare => IconName::Users,
            SettingsPage::Mcp => IconName::Plug,
        }
    }
}

pub enum SettingsSheetEvent {
    /// A setting was saved. Re-read [`Settings::load`] to apply it.
    Changed,
    /// Esc or a click on the scrim. The sheet has already started hiding.
    Dismissed,
    /// Open this file in the workspace (an MCP server's Edit). The sheet
    /// has already started hiding.
    OpenFile(PathBuf),
    /// Open the Flock flow editor on this flow (Models & roles › Advanced:
    /// Edit, or a new flow). The sheet has already started hiding.
    EditFlow(dove_flow::model::FlowId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setting {
    Theme,
    Material,
    DockLabels,
    NestEnabled,
    NestOpensAs,
    Pace,
    FilesDrawerPinned,
    FolderPopovers,
    Keymap,
    SmoothCaret,
    SmoothScroll,
    TypingAnimation,
    LeanLook,
    OpenProblemsOnFailure,
    FormatOnSave,
    ResumeInterrupted,
    GuardAutoContinue,
    ShareNetwork,
    TeamAskFirst,
}

enum Control {
    /// A segmented control with these options.
    Choice(&'static [&'static str]),
    Switch,
}

struct RowSpec {
    setting: Setting,
    page: SettingsPage,
    group: &'static str,
    title: &'static str,
    description: &'static str,
    control: Control,
}

/// Option labels, in the order of the value arrays below.
/// In the order of `ThemeChoice::ALL`; the last follows the system.
#[cfg(windows)]
const THEME_LABELS: &[&str] = &["Dusk", "Ivory", "Match Windows"];
#[cfg(not(windows))]
const THEME_LABELS: &[&str] = &["Dusk", "Ivory", "Match system"];
const MATERIALS: [Material; 3] = [Material::Glass, Material::Clear, Material::Solid];
const MATERIAL_LABELS: &[&str] = &["Glass", "Clear", "Solid"];
const DOCK_LABELS: [DockLabels; 3] = [DockLabels::Active, DockLabels::All, DockLabels::None];
const DOCK_LABEL_LABELS: &[&str] = &["Active", "All", "None"];
const NEST_MODES: [NestMode; 2] = [NestMode::Hold, NestMode::Toggle];
const NEST_MODE_LABELS: &[&str] = &["Hold", "Toggle"];
const PACES: [Pace; 3] = [Pace::Calm, Pace::Balanced, Pace::Fast];
const PACE_LABELS: &[&str] = &["Calm", "Balanced", "Fast"];
const SHARE_NETWORKS: [ShareNetwork; 2] = [ShareNetwork::Public, ShareNetwork::Local];
const SHARE_NETWORK_LABELS: &[&str] = &["Public", "Local"];
const TEAM_CONFLICT_LABELS: &[&str] = &["Coordinate", "Ask me first"];
/// How long an unanswered guard pause waits before it goes on (`None`:
/// until answered).
const AUTO_CONTINUES: [Option<Duration>; 4] =
    [Some(Duration::from_secs(30)), Some(Duration::from_secs(120)), Some(Duration::from_secs(600)), None];
const AUTO_CONTINUE_LABELS: &[&str] = &["30 s", "2 min", "10 min", "Wait"];

/// Every row, grouped: rows of one page and group are consecutive.
static ROWS: [RowSpec; 19] = [
    RowSpec {
        setting: Setting::Theme,
        page: SettingsPage::Appearance,
        group: "Theme",
        title: "Theme",
        description: "Dusk is warm charcoal, Ivory is warm light; or follow the system's light or dark.",
        control: Control::Choice(THEME_LABELS),
    },
    RowSpec {
        setting: Setting::Material,
        page: SettingsPage::Appearance,
        group: "Window",
        title: "Material",
        description: "Glass shows the blurred desktop through the window, Clear frosts it lighter, \
            Solid is opaque. Applies on next launch.",
        control: Control::Choice(MATERIAL_LABELS),
    },
    RowSpec {
        setting: Setting::SmoothCaret,
        page: SettingsPage::Appearance,
        group: "Motion",
        title: "Smooth caret",
        description: "The caret glides to where it moves instead of jumping.",
        control: Control::Switch,
    },
    RowSpec {
        setting: Setting::SmoothScroll,
        page: SettingsPage::Appearance,
        group: "Motion",
        title: "Smooth scrolling",
        description: "Wheel and keyboard scrolling ease to a stop instead of stepping.",
        control: Control::Switch,
    },
    RowSpec {
        setting: Setting::TypingAnimation,
        page: SettingsPage::Appearance,
        group: "Motion",
        title: "Typing animation",
        description: "Characters you type ease in as they appear.",
        control: Control::Switch,
    },
    // Shown where a software adapter draws dove, under the adapter's name
    // (`render_graphics`).
    RowSpec {
        setting: Setting::LeanLook,
        page: SettingsPage::Appearance,
        group: "Graphics",
        title: "Lean look",
        description: "Without a graphics card: an opaque window, no motion and a caret that does not blink, \
            whatever Material and Motion say. Applies on next launch.",
        control: Control::Switch,
    },
    RowSpec {
        setting: Setting::DockLabels,
        page: SettingsPage::Navigation,
        group: "Dock",
        title: "Labels",
        description: "Name the active block, every block, or none.",
        control: Control::Choice(DOCK_LABEL_LABELS),
    },
    RowSpec {
        setting: Setting::NestEnabled,
        page: SettingsPage::Navigation,
        group: "Overview",
        title: "Nest overview",
        description: "Zoom out to every block in the workspace as cards, to jump or rearrange fast.",
        control: Control::Switch,
    },
    RowSpec {
        setting: Setting::NestOpensAs,
        page: SettingsPage::Navigation,
        group: "Overview",
        title: "Opens as",
        description: "Hold: peek while the keys are down, release to jump. Toggle: stays until Esc.",
        control: Control::Choice(NEST_MODE_LABELS),
    },
    RowSpec {
        setting: Setting::Pace,
        page: SettingsPage::Navigation,
        group: "Pace",
        title: "Pace",
        description: "How fast motion runs. Calm slows every animation down, Fast cuts them to 80 ms.",
        control: Control::Choice(PACE_LABELS),
    },
    RowSpec {
        setting: Setting::FilesDrawerPinned,
        page: SettingsPage::Navigation,
        group: "Files",
        title: "Pin the files drawer at launch",
        description: concat!("Start with the tree docked on the left. ", crate::actions::secondary_name!(), "+B still hides it."),
        control: Control::Switch,
    },
    RowSpec {
        setting: Setting::FolderPopovers,
        page: SettingsPage::Navigation,
        group: "Files",
        title: "Folder popovers in the path",
        description: "Click any folder in the path bar to browse it in place.",
        control: Control::Switch,
    },
    RowSpec {
        setting: Setting::Keymap,
        page: SettingsPage::Navigation,
        group: "Keyboard",
        title: "Keys",
        description: "Start from shortcuts you know: on top of dove's own, VS Code's, JetBrains' \
            or Vim's window keys. Switches at once.",
        control: Control::Choice(&KEY_LABELS),
    },
    RowSpec {
        setting: Setting::OpenProblemsOnFailure,
        page: SettingsPage::Toolchains,
        group: "Build",
        title: "Show problems when a build fails",
        description: "A failed build, check or test opens the problems block at the first error. \
            Focus stays where it was.",
        control: Control::Switch,
    },
    RowSpec {
        setting: Setting::FormatOnSave,
        page: SettingsPage::Toolchains,
        group: "Editor",
        title: "Format on save",
        description: "Saving a file first formats it with its language server, where the server formats.",
        control: Control::Switch,
    },
    // Under the models and roles (`render_content`).
    RowSpec {
        setting: Setting::ResumeInterrupted,
        page: SettingsPage::Models,
        group: "When dove reopens",
        title: "Resume interrupted agents",
        description: "Agents that were working when dove closed or crashed go on from where they stopped as soon \
            as their chat reopens. Off: they show as interrupted and wait for you to press Resume.",
        control: Control::Switch,
    },
    // Under the guard list (`render_content`).
    RowSpec {
        setting: Setting::GuardAutoContinue,
        page: SettingsPage::Guards,
        group: "When nobody answers",
        title: "Paused guards continue after",
        description: "A guard that pauses an agent and gets no answer lets it go on, as if you clicked Continue, \
            so an unattended run doesn't wait forever; the chat notes that nobody answered. Wait: the agent waits \
            until you answer.",
        control: Control::Choice(AUTO_CONTINUE_LABELS),
    },
    RowSpec {
        setting: Setting::ShareNetwork,
        page: SettingsPage::LiveShare,
        group: "Connection",
        title: "Network",
        description: "Public works across networks, through an encrypted relay when no direct path can be made. \
            Local reaches doves on the same network or VPN only.",
        control: Control::Choice(SHARE_NETWORK_LABELS),
    },
    RowSpec {
        setting: Setting::TeamAskFirst,
        page: SettingsPage::LiveShare,
        group: "Agents",
        title: "Conflicting edits",
        description: "When an agent's edit would change the same lines as a teammate's. Coordinate: dove stops \
            the edit until the agent has agreed on it with the teammate's agent. Ask me first: the agent waits \
            for you to decide.",
        control: Control::Choice(TEAM_CONFLICT_LABELS),
    },
];

// Sizes from the design (design/code/settings-sheet-*.html) that no token covers.
const SHEET_MARGIN: f32 = 24.;
const SIDEBAR_WIDTH: f32 = 250.;
const SIDEBAR_TITLE_SIZE: f32 = 17.;
const SEARCH_HEIGHT: f32 = 32.;
const CONTROL_RADIUS: f32 = 9.;
const NAV_HEIGHT: f32 = 34.;
const NAV_GAP: f32 = 2.;
const NAV_ICON: f32 = 15.;
const PAGE_TITLE_SIZE: f32 = 22.;
const ROW_TITLE_SIZE: f32 = 13.5;
const KBD_SIZE: f32 = 10.5;
const SEG_PAD: f32 = 2.;
const SEG_GAP: f32 = 2.;
const SEG_PAD_X: f32 = 12.;
const SEG_PAD_Y: f32 = 5.;
const SEG_RADIUS: f32 = 7.;
const TOGGLE_WIDTH: f32 = 38.;
const TOGGLE_HEIGHT: f32 = 22.;
const TOGGLE_KNOB: f32 = 18.;
const TOOL_ROLE_WIDTH: f32 = 120.;
const TOOL_ROW_HEIGHT: f32 = 40.;
const TOOL_HEADER_HEIGHT: f32 = 44.;
const TOOL_ICON: f32 = 18.;
const TOOLCHAIN_NAME_SIZE: f32 = 14.;
// MCP servers (design/code/frame-settings-mcp-servers-ivory.html).
/// The row links ("Sign in", "Edit").
const META_SIZE: f32 = 12.;
const MCP_TILE: f32 = 32.;
const MCP_TILE_RADIUS: f32 = 9.;
const MCP_ICON: f32 = 17.;
const MCP_TAG_RADIUS: f32 = 6.;
const MCP_SCOPE_ICON: f32 = 11.;
const MCP_BANNER_RADIUS: f32 = 12.;
const MCP_BANNER_ICON: f32 = 15.;
/// The stack of tools whose configs declare a server: logos with a 2px
/// ring, overlapping by 6px, the rest behind a `+N` circle.
const MCP_SOURCE: f32 = 20.;
const MCP_SOURCE_RING: f32 = 2.;
const MCP_SOURCE_OVERLAP: f32 = 6.;
const MCP_SOURCE_MORE_SIZE: f32 = 8.;
const MCP_MAX_SOURCES: usize = 3;
/// The widest an MCP status pill gets ("Error: …" truncates).
const MCP_STATUS_MAX: f32 = 220.;
/// Where the sign-in strip under an MCP row starts: past the tile.
const MCP_STRIP_INDENT: f32 = 16. + MCP_TILE + 12.;
/// The design's `auto` line height: Inter's and JetBrains Mono's own
/// metrics (CSS `normal`), not GPUI's default of 1.618.
const LINE_HEIGHT: f32 = 1.21;
const MONO_LINE_HEIGHT: f32 = 1.32;
/// The selected segment's `0 1 3` shadow is black at 9.4% in the design:
/// the theme's shadow colour (20% in Ivory) scaled down to match.
const SEG_SHADOW_OPACITY: f32 = 0.47;

/// Entrance fade of the overlay.
const FADE_IN: Duration = Duration::from_millis(180);
/// Exit fade; the sheet is removed once it ends.
const FADE_OUT: Duration = Duration::from_millis(140);
/// Fade and lift of each row as a page comes in.
const ROW_IN: Duration = Duration::from_millis(200);
/// How far the sheet rises from, and rows lift from.
const RISE_FROM: f32 = 24.;
const ROW_LIFT: f32 = 4.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Hidden,
    Open,
    /// Fading out; becomes `Hidden` when the fade ends.
    Closing,
}

/// A detected toolchain, formatted once for drawing.
struct ChainView {
    name: SharedString,
    icon: PathBuf,
    headline: Option<SharedString>,
    detected: bool,
    tools: Vec<ToolView>,
    /// Lower-case name, roles and tool names, for search.
    haystack: String,
}

struct ToolView {
    role: &'static str,
    /// "clang 19.1.7", or the program name when it has no version.
    label: SharedString,
    /// The folder it lives in, or "not found".
    location: SharedString,
    found: bool,
    /// For a language server: the program, to look its state up by.
    server: Option<SharedString>,
}

impl ChainView {
    fn new(chain: Toolchain) -> Self {
        let detected = chain.detected();
        let mut haystack = chain.name.to_lowercase();
        let tools = chain
            .tools
            .into_iter()
            .map(|tool| {
                haystack.push(' ');
                haystack.push_str(&tool.role.to_lowercase());
                haystack.push(' ');
                haystack.push_str(&tool.name.to_lowercase());
                let label = match &tool.version {
                    Some(version) => format!("{} {version}", tool.name).into(),
                    None => tool.name.clone(),
                };
                let location = match tool.path.as_deref().and_then(|path| path.parent()) {
                    Some(dir) => home_relative(dir),
                    None => SharedString::new_static("not found"),
                };
                ToolView {
                    role: tool.role,
                    label,
                    location,
                    found: tool.path.is_some(),
                    server: (tool.role == "Language server").then(|| tool.name.clone()),
                }
            })
            .collect();
        Self {
            name: SharedString::new_static(chain.name),
            icon: chain.icon,
            headline: chain.headline,
            detected,
            tools,
            haystack,
        }
    }
}

/// An MCP server, once however many tools' configs declare it.
struct McpView {
    name: SharedString,
    /// "stdio" or "http".
    kind: &'static str,
    /// The command line for stdio, the URL for http.
    transport: SharedString,
    scope: McpScope,
    /// The tools whose configs declare it, in scan order.
    sources: Vec<McpSource>,
    /// "+2" for the tools past the first [`MCP_MAX_SOURCES`].
    more: Option<SharedString>,
    /// The first config it was read from: Edit opens it. `None` for a
    /// server only Flock's own config lists.
    config_path: Option<PathBuf>,
    /// Lower-case name, transport, scope, configs and tools, for search.
    haystack: String,
}

/// A sign-in, sign-out or approval running for an MCP server.
enum McpAction {
    SignIn {
        server: SharedString,
        bridge: Arc<Bridge>,
        /// The authorization page, to open again.
        url: Option<String>,
        /// The paste field's message while it is shown.
        prompt: Option<SharedString>,
        _events: Task<()>,
    },
    SignOut {
        server: SharedString,
    },
    Allow {
        server: SharedString,
    },
}

impl McpAction {
    fn server(&self) -> &SharedString {
        match self {
            McpAction::SignIn { server, .. } | McpAction::SignOut { server } | McpAction::Allow { server } => server,
        }
    }
}

/// How an MCP status pill reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Done,
    Warning,
    Danger,
    Muted,
}

/// What an MCP server's row offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpLink {
    SignIn,
    SignOut,
    /// Let a project's local server run.
    Allow,
    /// Start a failing local server again.
    Retry,
}

/// A server's status pill and link: its status in the newest session that
/// runs it, else whether a login is stored. A server that connects without
/// a login offers no sign-in; a local server offers Allow while its
/// project's command line waits for approval, and Retry while failing.
fn mcp_row_state(auth: &McpServerAuth) -> (Option<(SharedString, Tone)>, Option<McpLink>) {
    let pill = match &auth.status {
        Some(McpStatus::Connected) => Some(("Connected".into(), Tone::Done)),
        Some(McpStatus::NeedsSignIn) => Some(("Needs sign-in".into(), Tone::Warning)),
        Some(McpStatus::NeedsApproval) => Some(("Needs your approval".into(), Tone::Warning)),
        Some(McpStatus::Failed(message)) => Some((format!("Error: {message}").into(), Tone::Danger)),
        Some(McpStatus::Disconnected(_)) => Some(("Disconnected".into(), Tone::Muted)),
        Some(McpStatus::Connecting) => Some(("Connecting".into(), Tone::Muted)),
        Some(McpStatus::Disabled) => Some(("Disabled".into(), Tone::Muted)),
        None if auth.needs_approval.is_some() => Some(("Needs your approval".into(), Tone::Warning)),
        None if auth.signed_in => Some(("Signed in".into(), Tone::Done)),
        None => None,
    };
    let link = if auth.url.is_none() {
        if auth.needs_approval.is_some() {
            Some(McpLink::Allow)
        } else {
            matches!(auth.status, Some(McpStatus::Failed(_))).then_some(McpLink::Retry)
        }
    } else if auth.signed_in {
        Some(McpLink::SignOut)
    } else if matches!(auth.status, Some(McpStatus::Connected)) {
        None
    } else {
        Some(McpLink::SignIn)
    };
    (pill, link)
}

/// A tool in a server's stack.
struct McpSource {
    /// "Claude Code", "Codex", ..., or Flock.
    name: &'static str,
    /// Flock's info, for its logo; the other tools show `initials`.
    flock: Option<AgentInfo>,
    initials: SharedString,
}

impl McpSource {
    fn new(name: &'static str, flock: Option<AgentInfo>) -> Self {
        let initials: String = name.chars().next().into_iter().flat_map(char::to_uppercase).collect();
        Self { name, flock, initials: initials.into() }
    }
}

pub struct SettingsSheet {
    visibility: Visibility,
    page: SettingsPage,
    /// The stored settings as of the last show or change.
    settings: Settings,
    focus_handle: FocusHandle,
    restore_focus: Option<FocusHandle>,
    /// Set by `hide` so the next render can hand focus back.
    restore_pending: bool,
    /// Bumped on every show and hide so entrance and exit animations replay.
    generation: u64,
    /// Bumped when the content changes page, enters or leaves search results,
    /// or toolchains arrive, so rows stagger in again.
    content_generation: u64,
    close_task: Option<Task<()>>,

    search: Entity<InputState>,
    /// Lower-case words of the search query.
    query: Vec<String>,
    /// Rows matching the query, in `ROWS` order.
    matches: Vec<usize>,
    /// Indices into `toolchains` matching the query.
    chain_matches: Vec<usize>,
    /// Indices into `mcp_servers` matching the query.
    mcp_matches: Vec<usize>,
    /// Whether each page has anything matching the query.
    page_matches: [bool; PAGE_COUNT],
    results_summary: SharedString,
    /// Key chips of the shortcut that opens the sheet, e.g. ["Ctrl", ","].
    shortcut: Vec<SharedString>,

    /// Track geometry of each row's segmented control (`None` for switches).
    segments: Vec<Option<Rc<[(Pixels, Pixels)]>>>,
    /// Lower-case text of each row, for search.
    row_haystacks: Vec<String>,
    /// Where settings are stored, for the sidebar footer.
    settings_location: SharedString,

    toolchains: Option<Vec<ChainView>>,
    /// Set on every show: toolchains are detected again when the page opens.
    toolchains_stale: bool,
    detect_task: Option<Task<()>>,

    store: Entity<AgentStore>,
    /// The store's MCP servers, rebuilt on every [`AgentStoreEvent::Changed`].
    mcp_servers: Vec<McpView>,
    /// "Found 3 servers in ~/.claude.json, ~/.codex/config.toml and .mcp.json"
    mcp_note: SharedString,
    /// Whether the store is still loading (the MCP servers with it).
    loading: bool,

    /// The Providers and Models & roles pages.
    providers: Entity<ProvidersPage>,
    models: Entity<ModelsPage>,
    desktop_dock: Entity<DesktopDockPage>,
    guards: Entity<GuardsPage>,
    /// Toolchains › Language servers.
    language_servers: Entity<LanguageServersPage>,
    /// Live Share › You: the name teammates see.
    share_name: Entity<InputState>,
    /// `guards.teamAskFirst` in Flock's config, as of the last show or change.
    team_ask_first: bool,
    /// `guards.autoContinue` in Flock's config, likewise.
    guard_auto_continue: Option<Duration>,

    /// Flock's view of the MCP servers: remote servers' sign-in and status.
    mcp_auth: Vec<McpServerAuth>,
    mcp_auth_task: Option<Task<()>>,
    mcp_action: Option<McpAction>,
    /// The last failed sign-in or sign-out: the server and why.
    mcp_error: Option<(SharedString, SharedString)>,
    /// The paste field of an MCP sign-in.
    mcp_field: Entity<InputState>,

    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsSheetEvent> for SettingsSheet {}

impl Focusable for SettingsSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SettingsSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        let store = AgentStore::global(cx);
        let lsp_store = lsp::store(cx);
        let providers = cx.new(|cx| ProvidersPage::new(window, cx));
        let mcp_field = cx.new(|cx| InputState::new(window, cx));
        let models = cx.new(|cx| ModelsPage::new(window, cx));
        let desktop_dock = cx.new(DesktopDockPage::new);
        let guards = cx.new(GuardsPage::new);
        let language_servers = cx.new(|cx| LanguageServersPage::new(window, cx));
        let share_name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Your git user.name");
            if let Some(name) = Settings::load().live_share.name {
                input.set_value(name, window, cx);
            }
            input
        });
        let subscriptions = vec![
            cx.subscribe(&search, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value();
                    this.set_query(&value, cx);
                }
            }),
            cx.subscribe(&store, |this, _, event: &AgentStoreEvent, cx| {
                if matches!(event, AgentStoreEvent::Changed) {
                    this.rebuild_mcp(cx);
                    cx.notify();
                }
            }),
            // Language-server rows show whether their server runs.
            cx.observe(&lsp_store, |_, _, cx| cx.notify()),
            // The header's page buttons follow the pages' data.
            cx.observe(&providers, |_, _, cx| cx.notify()),
            cx.observe(&models, |_, _, cx| cx.notify()),
            cx.observe(&guards, |_, _, cx| cx.notify()),
            cx.observe(&language_servers, |_, _, cx| cx.notify()),
            cx.subscribe(&models, |this, _, event: &ModelsPageEvent, cx| match event {
                ModelsPageEvent::EditFlow(id) => {
                    this.hide(cx);
                    cx.emit(SettingsSheetEvent::EditFlow(id.clone()));
                }
            }),
            cx.subscribe_in(&mcp_field, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_mcp_paste(window, cx);
                }
            }),
            cx.subscribe(&share_name, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let name = input.read(cx).value().trim().to_string();
                    if this.settings.live_share.name.as_deref().unwrap_or_default() != name {
                        this.update_settings(cx, |stored, _| stored.live_share.name = (!name.is_empty()).then_some(name));
                    }
                }
            }),
        ];

        let t = tokens(cx);
        let segments = ROWS
            .iter()
            .map(|row| match row.control {
                Control::Choice(labels) => Some(measure_segments(labels, window, &t)),
                Control::Switch => None,
            })
            .collect();
        let row_haystacks = ROWS
            .iter()
            .map(|row| {
                let mut text = format!(
                    "{} {} {} {}",
                    row.page.title(),
                    row.group,
                    row.title,
                    row.description
                );
                if let Control::Choice(labels) = row.control {
                    for label in labels {
                        text.push(' ');
                        text.push_str(label);
                    }
                }
                text.to_lowercase()
            })
            .collect();
        let settings_location =
            format!("Settings sync to {}", home_relative(&settings::config_dir().join("settings.json"))).into();

        let mut sheet = Self {
            visibility: Visibility::Hidden,
            page: SettingsPage::Appearance,
            settings: Settings::load(),
            focus_handle: cx.focus_handle(),
            restore_focus: None,
            restore_pending: false,
            generation: 0,
            content_generation: 0,
            close_task: None,
            search,
            query: Vec::new(),
            matches: Vec::new(),
            chain_matches: Vec::new(),
            mcp_matches: Vec::new(),
            page_matches: [true; PAGE_COUNT],
            results_summary: SharedString::default(),
            shortcut: Vec::new(),
            segments,
            row_haystacks,
            settings_location,
            toolchains: None,
            toolchains_stale: true,
            detect_task: None,
            store,
            mcp_servers: Vec::new(),
            mcp_note: SharedString::default(),
            loading: true,
            providers,
            models,
            desktop_dock,
            guards,
            language_servers,
            share_name,
            team_ask_first: team_ask_first(),
            guard_auto_continue: guard_auto_continue(),
            mcp_auth: Vec::new(),
            mcp_auth_task: None,
            mcp_action: None,
            mcp_error: None,
            mcp_field,
            _subscriptions: subscriptions,
        };
        sheet.rebuild_mcp(cx);
        sheet
    }

    /// Open the sheet on `page`, or switch to `page` when it is open.
    pub fn show(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = Settings::load();
        self.team_ask_first = team_ask_first();
        self.guard_auto_continue = guard_auto_continue();
        if self.visibility != Visibility::Open {
            if self.visibility == Visibility::Hidden {
                self.restore_focus = window.focused(cx);
            }
            self.visibility = Visibility::Open;
            self.generation += 1;
            self.content_generation += 1;
            self.restore_pending = false;
            self.close_task = None;
            self.toolchains_stale = true;
            if !self.query.is_empty() {
                self.search.update(cx, |input, cx| input.set_value("", window, cx));
                self.set_query("", cx);
            }
        }
        self.set_page(page, cx);
        self.search.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Read the data a page shows when it opens.
    fn page_opened(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        match page {
            SettingsPage::Providers => self.providers.update(cx, |providers, cx| providers.reload(cx)),
            SettingsPage::Models => self.models.update(cx, |models, cx| models.reload(cx)),
            SettingsPage::DesktopDock => self.desktop_dock.update(cx, |page, cx| page.reload(cx)),
            SettingsPage::Guards => {
                let root = project_root(cx);
                self.guards.update(cx, |page, cx| page.reload(root, cx))
            }
            SettingsPage::Mcp => self.refresh_mcp_auth(cx),
            _ => {}
        }
    }

    /// Cancel what a page has open (a login's paste, the picker).
    fn close_pages(&mut self, cx: &mut Context<Self>) {
        self.providers.update(cx, |providers, cx| providers.close(cx));
        self.models.update(cx, |models, cx| models.close(cx));
        self.guards.update(cx, |guards, cx| guards.close(cx));
        self.cancel_mcp_sign_in(cx);
    }

    /// Fade the sheet out. Focus returns to what had it before [`Self::show`]
    /// unless something else took it meanwhile.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if self.visibility != Visibility::Open {
            return;
        }
        self.visibility = Visibility::Closing;
        self.generation += 1;
        self.restore_pending = true;
        self.close_pages(cx);
        let fade = motion::duration(FADE_OUT, cx);
        self.close_task = Some(cx.spawn(async move |this, cx| {
            if !fade.is_zero() {
                cx.background_executor().timer(fade).await;
            }
            let _ = this.update(cx, |this, cx| {
                if this.visibility == Visibility::Closing {
                    this.visibility = Visibility::Hidden;
                    this.close_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Whether the sheet is open (not hidden, and not fading out).
    pub fn is_visible(&self) -> bool {
        self.visibility == Visibility::Open
    }

    /// For the automation harness's `state`: the page shown and, on
    /// Guards, its editor and click targets.
    #[cfg(automation)]
    pub fn automation_state(&self, cx: &App) -> serde_json::Value {
        serde_json::json!({
            "visible": self.is_visible(),
            "page": self.page.title(),
            "guards": (self.page == SettingsPage::Guards).then(|| self.guards.read(cx).automation_state(cx)),
            "language_servers": (self.page == SettingsPage::Toolchains)
                .then(|| self.language_servers.read(cx).automation_state(cx)),
        })
    }

    /// The key chips shown in the search field for the shortcut that opens
    /// the sheet, e.g. `["Ctrl", ","]`. Empty shows none.
    pub fn set_shortcut(&mut self, chips: Vec<SharedString>, cx: &mut Context<Self>) {
        self.shortcut = chips;
        cx.notify();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.hide(cx);
        cx.emit(SettingsSheetEvent::Dismissed);
    }

    fn set_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        if self.page != page {
            self.close_pages(cx);
            self.page = page;
            self.content_generation += 1;
        }
        self.page_opened(page, cx);
        if page == SettingsPage::Toolchains
            && self.detect_task.is_none()
            && (self.toolchains.is_none() || self.toolchains_stale)
        {
            self.detect(cx);
        }
        cx.notify();
    }

    fn select_page(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            self.search.update(cx, |input, cx| input.set_value("", window, cx));
            self.set_query("", cx);
        }
        self.set_page(page, cx);
    }

    fn detect(&mut self, cx: &mut Context<Self>) {
        self.toolchains_stale = false;
        self.language_servers.update(cx, |page, cx| page.reload(cx));
        let work = cx.background_executor().spawn(toolchains::detect());
        self.detect_task = Some(cx.spawn(async move |this, cx| {
            let found = work.await;
            let _ = this.update(cx, |this, cx| {
                this.detect_task = None;
                this.toolchains = Some(found.into_iter().map(ChainView::new).collect());
                this.content_generation += 1;
                this.refilter(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Format the store's MCP servers for drawing. Runs when the store
    /// changes, never per frame.
    fn rebuild_mcp(&mut self, cx: &App) {
        let store = self.store.read(cx);
        let loading = store.loading();
        let root = project_root(cx);
        let (mut servers, note) = mcp_views(store.mcp_servers(), root.as_deref());
        add_flock_servers(&mut servers, &self.mcp_auth, store.flock());
        self.mcp_servers = servers;
        self.mcp_note = note;
        if loading != self.loading {
            // The servers arrived (or a rescan started): stagger rows in again.
            self.loading = loading;
            self.content_generation += 1;
        }
        self.refilter(cx);
    }

    /// Hide the sheet and ask the workspace to open an MCP server's config.
    fn edit_mcp(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.mcp_servers.get(ix).and_then(|server| server.config_path.clone()) else {
            return;
        };
        self.hide(cx);
        cx.emit(SettingsSheetEvent::OpenFile(path));
    }

    /// Read Flock's sign-in state and status of the project's MCP servers.
    fn refresh_mcp_auth(&mut self, cx: &mut Context<Self>) {
        let Some(root) = project_root(cx) else { return };
        let work = cx
            .background_executor()
            .spawn(async move { native::mcp_servers(&root).map_err(|err| format!("{err:#}")) });
        self.mcp_auth_task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.mcp_auth_task = None;
                match result {
                    Ok(servers) => this.mcp_auth = servers,
                    Err(err) => log::warn!("reading Flock's MCP servers: {err}"),
                }
                this.rebuild_mcp(cx);
                cx.notify();
            });
        }));
    }

    /// Flock's state of a server row: a remote server's sign-in, or a
    /// project's local server waiting for approval or failing.
    fn mcp_auth_for(&self, server: &McpView) -> Option<&McpServerAuth> {
        let remote = server.kind == "http";
        self.mcp_auth.iter().find(|auth| {
            *auth.name == *server.name
                && auth.url.is_some() == remote
                && (remote || auth.needs_approval.is_some() || matches!(auth.status, Some(McpStatus::Failed(_))))
        })
    }

    /// Start a failing local server again in running sessions.
    fn mcp_retry(&mut self, server: SharedString, cx: &mut Context<Self>) {
        self.mcp_error = None;
        let name = server.to_string();
        let work = cx.background_executor().spawn(async move { native::mcp_retry(&name).map_err(|err| format!("{err:#}")) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(err) = result {
                    this.mcp_error = Some((server, format!("Couldn't retry it: {err}").into()));
                }
                this.refresh_mcp_auth(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Let a project's local server run (remembered for this project), and
    /// start it in running sessions.
    fn mcp_allow(&mut self, server: SharedString, cx: &mut Context<Self>) {
        let Some(root) = project_root(cx) else { return };
        if self.mcp_action.is_some() {
            return;
        }
        self.mcp_error = None;
        let name = server.to_string();
        let work = cx
            .background_executor()
            .spawn(async move { native::mcp_allow(&root, &name).map_err(|err| format!("{err:#}")) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                let server = this.mcp_action.take().map(|action| action.server().clone());
                if let (Some(server), Err(err)) = (server, result) {
                    this.mcp_error = Some((server, format!("Couldn't allow it: {err}").into()));
                }
                this.refresh_mcp_auth(cx);
                cx.notify();
            });
        })
        .detach();
        self.mcp_action = Some(McpAction::Allow { server });
        cx.notify();
    }

    /// Sign in to a remote server: the browser flow on its own thread, with
    /// the paste strip under the row when the flow asks for it.
    fn mcp_sign_in(&mut self, server: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = project_root(cx) else { return };
        if self.mcp_action.is_some() {
            return;
        }
        self.mcp_error = None;
        let name = server.to_string();
        let (bridge, rx) = match login::spawn("flock-mcp-login", move |ui| native::mcp_login(&root, &name, ui)) {
            Ok(login) => login,
            Err(err) => {
                self.mcp_error = Some((server, format!("Sign-in failed: {err}").into()));
                cx.notify();
                return;
            }
        };
        let events = cx.spawn_in(window, {
            let server = server.clone();
            async move |this, cx| {
                while let Ok(event) = rx.recv().await {
                    let finished = matches!(event, LoginEvent::Finished(_));
                    let alive = this.update_in(cx, |this, window, cx| this.on_mcp_login(&server, event, window, cx));
                    if finished || alive.is_err() {
                        break;
                    }
                }
            }
        });
        self.mcp_field.update(cx, |field, cx| {
            field.set_placeholder("Paste the URL the browser ended on, or the code", window, cx);
            field.set_value("", window, cx);
        });
        self.mcp_action = Some(McpAction::SignIn { server, bridge, url: None, prompt: None, _events: events });
        cx.notify();
    }

    fn on_mcp_login(&mut self, server: &SharedString, event: LoginEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(McpAction::SignIn { server: current, url, prompt, .. }) = &mut self.mcp_action else { return };
        if current != server {
            return;
        }
        match event {
            LoginEvent::OpenUrl(page) => {
                crate::automation::open_url(&page, cx);
                *url = Some(page);
            }
            LoginEvent::Prompt { prompt: asked, .. } => {
                *prompt = Some(asked.message.into());
                self.mcp_field.update(cx, |field, cx| field.focus(window, cx));
            }
            LoginEvent::Dismissed => *prompt = None,
            // An MCP server's OAuth has no device code; its progress shows
            // as the wait it already is.
            LoginEvent::DeviceCode(_) | LoginEvent::Progress(_) => {}
            LoginEvent::Finished(result) => {
                self.mcp_action = None;
                if let Err(err) = result {
                    self.mcp_error = Some((server.clone(), format!("Sign-in failed: {err}").into()));
                }
                self.refresh_mcp_auth(cx);
            }
        }
        cx.notify();
    }

    /// ↵ in the paste field: hand the redirect URL or code to the login.
    fn submit_mcp_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.mcp_field.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some(McpAction::SignIn { bridge, prompt, .. }) = &mut self.mcp_action
            && prompt.take().is_some()
        {
            bridge.answer(text);
            self.mcp_field.update(cx, |field, cx| field.set_value("", window, cx));
            cx.notify();
        }
    }

    /// Cancel a sign-in waiting on the browser or a paste; `false` when
    /// there was none.
    fn cancel_mcp_sign_in(&mut self, cx: &mut Context<Self>) -> bool {
        if !matches!(self.mcp_action, Some(McpAction::SignIn { .. })) {
            return false;
        }
        if let Some(McpAction::SignIn { bridge, .. }) = self.mcp_action.take() {
            bridge.close();
        }
        cx.notify();
        true
    }

    fn mcp_sign_out(&mut self, server: SharedString, cx: &mut Context<Self>) {
        let Some(root) = project_root(cx) else { return };
        if self.mcp_action.is_some() {
            return;
        }
        self.mcp_error = None;
        let name = server.to_string();
        let work = cx
            .background_executor()
            .spawn(async move { native::mcp_logout(&root, &name).map_err(|err| format!("{err:#}")) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                let server = this.mcp_action.take().map(|action| action.server().clone());
                if let (Some(server), Err(err)) = (server, result) {
                    this.mcp_error = Some((server, format!("Sign-out failed: {err}").into()));
                }
                this.refresh_mcp_auth(cx);
                cx.notify();
            });
        })
        .detach();
        self.mcp_action = Some(McpAction::SignOut { server });
        cx.notify();
    }

    fn set_query(&mut self, value: &str, cx: &mut Context<Self>) {
        let query: Vec<String> = value.split_whitespace().map(str::to_lowercase).collect();
        if query == self.query {
            return;
        }
        if query.is_empty() != self.query.is_empty() {
            self.content_generation += 1;
        }
        self.query = query;
        self.refilter(cx);
        cx.notify();
    }

    /// Recompute the search results for the current query.
    fn refilter(&mut self, cx: &App) {
        let query = &self.query;
        let hit = |haystack: &str| query.iter().all(|word| haystack.contains(word.as_str()));
        self.matches = (0..ROWS.len())
            .filter(|ix| row_shown(ROWS[*ix].setting, cx) && hit(&self.row_haystacks[*ix]))
            .collect();
        self.chain_matches = self
            .toolchains
            .iter()
            .flatten()
            .enumerate()
            .filter(|(_, chain)| hit(&chain.haystack))
            .map(|(ix, _)| ix)
            .collect();
        self.mcp_matches = self
            .mcp_servers
            .iter()
            .enumerate()
            .filter(|(_, server)| hit(&server.haystack))
            .map(|(ix, _)| ix)
            .collect();
        let mut page_matches = [false; PAGE_COUNT];
        for ix in &self.matches {
            page_matches[ROWS[*ix].page.index()] = true;
        }
        let listed = [
            (SettingsPage::Toolchains, self.chain_matches.is_empty()),
            // The surfaces match by their title only.
            (SettingsPage::Providers, true),
            (SettingsPage::Models, true),
            (SettingsPage::DesktopDock, true),
            (SettingsPage::Guards, true),
            (SettingsPage::Mcp, self.mcp_matches.is_empty()),
        ];
        for (page, none) in listed {
            if !none || hit(&page.title().to_lowercase()) {
                page_matches[page.index()] = true;
            }
        }
        self.page_matches = page_matches;

        let found = self.matches.len() + self.chain_matches.len() + self.mcp_matches.len();
        self.results_summary = match found {
            0 => "Nothing matches. Try another word.".into(),
            1 => "1 result".into(),
            n => format!("{n} results").into(),
        };
    }

    /// Load the stored settings, apply `change`, save and announce it.
    fn update_settings(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings, &mut App)) {
        let mut stored = Settings::load();
        change(&mut stored, cx);
        if let Err(err) = stored.save() {
            log::warn!("could not save settings: {err:#}");
        }
        self.settings = stored;
        cx.emit(SettingsSheetEvent::Changed);
        cx.notify();
    }

    fn choose(&mut self, setting: Setting, index: usize, cx: &mut Context<Self>) {
        if self.selected(setting, cx) == index {
            return;
        }
        if setting == Setting::TeamAskFirst {
            // Flock's guard settings, not dove's.
            let ask = index == 1;
            match dove_agents::native::agent_dir() {
                Some(dir) => match dove_agent::guards::set_team_ask_first(&dir, ask) {
                    Ok(()) => self.team_ask_first = ask,
                    Err(err) => log::warn!("could not save the Live Share conflict setting: {err:#}"),
                },
                None => log::warn!("Flock has no configuration folder for the Live Share conflict setting"),
            }
            cx.notify();
            return;
        }
        if setting == Setting::GuardAutoContinue {
            // Flock's guard settings, not dove's.
            let wait = AUTO_CONTINUES[index];
            match dove_agents::native::agent_dir() {
                Some(dir) => match dove_agent::guards::set_auto_continue(&dir, wait) {
                    Ok(()) => self.guard_auto_continue = wait,
                    Err(err) => log::warn!("could not save the paused guards setting: {err:#}"),
                },
                None => log::warn!("Flock has no configuration folder for the paused guards setting"),
            }
            cx.notify();
            return;
        }
        self.update_settings(cx, |stored, cx| match setting {
            Setting::Theme => {
                let choice = ThemeChoice::ALL[index];
                apply_theme(choice.resolve(cx.window_appearance()), cx);
                stored.theme = Some(choice.setting().to_string());
            }
            Setting::Material => stored.material = MATERIALS[index],
            Setting::DockLabels => stored.dock_labels = DOCK_LABELS[index],
            Setting::NestOpensAs => stored.nest_opens_as = NEST_MODES[index],
            Setting::Pace => {
                motion::set_pace(PACES[index], cx);
                stored.pace = PACES[index];
            }
            Setting::ShareNetwork => stored.live_share.network = SHARE_NETWORKS[index],
            Setting::Keymap => {
                // `from` is what is bound now: the value on disk, not the
                // sheet's cached copy, which first run may have changed.
                let to = Keymap::ALL[index];
                keymap::switch(stored.keymap, to, cx);
                stored.keymap = to;
            }
            Setting::NestEnabled
            | Setting::FilesDrawerPinned
            | Setting::FolderPopovers
            | Setting::SmoothCaret
            | Setting::SmoothScroll
            | Setting::TypingAnimation
            | Setting::LeanLook
            | Setting::OpenProblemsOnFailure
            | Setting::FormatOnSave
            | Setting::ResumeInterrupted
            | Setting::GuardAutoContinue
            | Setting::TeamAskFirst => {}
        });
    }

    fn flip(&mut self, setting: Setting, cx: &mut Context<Self>) {
        self.update_settings(cx, |stored, _| match setting {
            Setting::NestEnabled => stored.nest_enabled = !stored.nest_enabled,
            Setting::FilesDrawerPinned => stored.files_drawer_pinned = !stored.files_drawer_pinned,
            Setting::FolderPopovers => stored.folder_popovers = !stored.folder_popovers,
            Setting::SmoothCaret => stored.smooth_caret = !stored.smooth_caret,
            Setting::SmoothScroll => stored.smooth_scroll = !stored.smooth_scroll,
            Setting::TypingAnimation => stored.typing_animation = !stored.typing_animation,
            Setting::LeanLook => stored.lean_look = !stored.lean_look,
            Setting::OpenProblemsOnFailure => stored.open_problems_on_failure = !stored.open_problems_on_failure,
            Setting::FormatOnSave => stored.format_on_save = !stored.format_on_save,
            Setting::ResumeInterrupted => stored.resume_interrupted_agents = !stored.resume_interrupted_agents,
            Setting::Theme
            | Setting::Material
            | Setting::DockLabels
            | Setting::NestOpensAs
            | Setting::Pace
            | Setting::ShareNetwork
            | Setting::Keymap
            | Setting::GuardAutoContinue
            | Setting::TeamAskFirst => {}
        });
    }

    /// The selected option of a segmented setting.
    fn selected(&self, setting: Setting, cx: &App) -> usize {
        let s = &self.settings;
        match setting {
            Setting::Theme => ThemeChoice::ALL
                .iter()
                .position(|choice| *choice == ThemeChoice::from_setting(s.theme.as_deref())),
            Setting::Material => MATERIALS.iter().position(|m| *m == s.material.on_this_system()),
            Setting::DockLabels => DOCK_LABELS.iter().position(|l| *l == s.dock_labels),
            Setting::NestOpensAs => NEST_MODES.iter().position(|m| *m == s.nest_opens_as),
            Setting::Pace => PACES.iter().position(|p| *p == motion::pace(cx)),
            Setting::ShareNetwork => SHARE_NETWORKS.iter().position(|n| *n == s.live_share.network),
            Setting::TeamAskFirst => Some(usize::from(self.team_ask_first)),
            Setting::GuardAutoContinue => AUTO_CONTINUES.iter().position(|wait| *wait == self.guard_auto_continue),
            Setting::Keymap => Keymap::ALL.iter().position(|k| *k == s.keymap),
            Setting::NestEnabled
            | Setting::FilesDrawerPinned
            | Setting::FolderPopovers
            | Setting::SmoothCaret
            | Setting::SmoothScroll
            | Setting::TypingAnimation
            | Setting::LeanLook
            | Setting::OpenProblemsOnFailure
            | Setting::FormatOnSave
            | Setting::ResumeInterrupted => None,
        }
        .unwrap_or(0)
    }

    fn is_on(&self, setting: Setting) -> bool {
        let s = &self.settings;
        match setting {
            Setting::NestEnabled => s.nest_enabled,
            Setting::FilesDrawerPinned => s.files_drawer_pinned,
            Setting::FolderPopovers => s.folder_popovers,
            Setting::SmoothCaret => s.smooth_caret,
            Setting::SmoothScroll => s.smooth_scroll,
            Setting::TypingAnimation => s.typing_animation,
            Setting::LeanLook => s.lean_look,
            Setting::OpenProblemsOnFailure => s.open_problems_on_failure,
            Setting::FormatOnSave => s.format_on_save,
            Setting::ResumeInterrupted => s.resume_interrupted_agents,
            Setting::Theme
            | Setting::Material
            | Setting::DockLabels
            | Setting::NestOpensAs
            | Setting::Pace
            | Setting::ShareNetwork
            | Setting::Keymap
            | Setting::GuardAutoContinue
            | Setting::TeamAskFirst => false,
        }
    }

    /// Whether a row can be changed: "Opens as" needs the nest overview on,
    /// and Material a system with Glass and Clear (not Windows 10).
    fn row_enabled(&self, setting: Setting) -> bool {
        match setting {
            Setting::NestOpensAs => self.settings.nest_enabled,
            Setting::Material => settings::translucency_available(),
            _ => true,
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.visibility != Visibility::Open || event.keystroke.modifiers.modified() {
            return;
        }
        // Up and Down walk the pages while the keys are the sheet's own: from
        // the search box (where the sheet opens) with nothing typed, not from
        // a field or a list inside a page.
        let step = match event.keystroke.key.as_str() {
            "up" => Some(false),
            "down" => Some(true),
            _ => None,
        };
        if let Some(down) = step {
            let own = self.focus_handle.is_focused(window) || self.search.read(cx).focus_handle(cx).is_focused(window);
            if own && self.query.is_empty() {
                cx.stop_propagation();
                let page = self.page.neighbour(down);
                self.select_page(page, window, cx);
            }
            return;
        }
        if event.keystroke.key != "escape" {
            return;
        }
        cx.stop_propagation();
        let handled = match self.page {
            SettingsPage::Providers => self.providers.update(cx, |providers, cx| providers.escape(window, cx)),
            SettingsPage::Models => self.models.update(cx, |models, cx| models.escape(cx)),
            SettingsPage::Guards => self.guards.update(cx, |guards, cx| guards.escape(cx)),
            SettingsPage::Mcp => self.cancel_mcp_sign_in(cx),
            _ => false,
        };
        if handled {
            return;
        }
        if self.query.is_empty() {
            self.dismiss(cx);
        } else {
            self.search.update(cx, |input, cx| input.set_value("", window, cx));
            self.set_query("", cx);
        }
    }

    // Drawing.

    fn render_sidebar(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let searching = !self.query.is_empty();
        let thumb_top = px((NAV_HEIGHT + NAV_GAP) * self.page.index() as f32);

        let nav = v_flex()
            .relative()
            .w_full()
            .gap(px(NAV_GAP))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .h(px(NAV_HEIGHT))
                    .rounded(px(CONTROL_RADIUS))
                    .bg(t.accent_tint)
                    .when(searching, |thumb| thumb.opacity(0.))
                    .with_spring(
                        "settings-nav-thumb",
                        SpringAnimation::new(motion::spring_move()).to(thumb_top),
                        |thumb, top| thumb.top(top),
                    ),
            )
            .children(SettingsPage::ALL.into_iter().map(|page| {
                let selected = page == self.page && !searching;
                let dimmed = searching && !self.page_matches[page.index()];
                let hover = t.hover_bg;
                h_flex()
                    .id(("settings-nav", page.index()))
                    .h(px(NAV_HEIGHT))
                    .w_full()
                    .gap(px(9.))
                    .px(px(10.))
                    .rounded(px(CONTROL_RADIUS))
                    .cursor_pointer()
                    .when(!selected, |item| item.hover(move |style| style.bg(hover)))
                    .when(dimmed, |item| item.opacity(0.45))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select_page(page, window, cx)
                    }))
                    .child(
                        Icon::new(page.icon())
                            .size(px(NAV_ICON))
                            .text_color(if selected { t.accent } else { t.text_secondary }),
                    )
                    .child(
                        div()
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                            .child(page.title()),
                    )
            }));

        v_flex()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .gap(px(2.))
            .py(px(16.))
            .px(px(12.))
            .bg(t.raised_bg.opacity(0.5))
            .child(
                div()
                    .px(px(4.))
                    .pb(px(10.))
                    .text_size(px(SIDEBAR_TITLE_SIZE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Settings"),
            )
            .child(
                h_flex()
                    .w_full()
                    .h(px(SEARCH_HEIGHT))
                    .gap(px(8.))
                    .px(px(10.))
                    .rounded(px(CONTROL_RADIUS))
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.border)
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .appearance(false)
                                .small()
                                .text_size(t.row_size),
                        ),
                    )
                    .children(self.shortcut.iter().map(|chip| kbd(chip.clone(), t))),
            )
            .child(div().h(px(8.)))
            .child(nav)
            .child(div().flex_1())
            .child(
                v_flex()
                    .w_full()
                    .gap(px(2.))
                    .text_size(t.status_size)
                    .text_color(t.text_muted)
                    .child(self.settings_location.clone())
                    .child(concat!("dove ", env!("CARGO_PKG_VERSION"))),
            )
    }

    fn render_header(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (title, description): (SharedString, SharedString) = if self.query.is_empty() {
            (self.page.title().into(), self.page.description().into())
        } else {
            ("Search".into(), self.results_summary.clone())
        };
        let show_rescan = self.query.is_empty() && self.page == SettingsPage::Toolchains;
        let detecting = self.detect_task.is_some();
        let hover = t.hover_bg;
        // Models & roles and Guards put their button where the close button
        // goes (Esc and the scrim still dismiss the sheet), beside a
        // description that may wrap; Providers leaves the place empty.
        let page_action = if self.query.is_empty() {
            match self.page {
                SettingsPage::Models => self.models.update(cx, |models, cx| models.header_action(t, cx)),
                SettingsPage::Guards => self.guards.update(cx, |guards, cx| guards.header_action(t, cx)),
                _ => None,
            }
        } else {
            None
        };
        let page_header =
            self.query.is_empty() && matches!(self.page, SettingsPage::Providers | SettingsPage::Models | SettingsPage::Guards);
        let show_close = !show_rescan && !page_header;

        h_flex()
            .flex_none()
            .w_full()
            .map(|header| if page_header { header.items_start() } else { header.items_center() })
            .gap(px(10.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(PAGE_TITLE_SIZE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(t.ui_size)
                            .when(page_header, |description| description.line_height(px(19.)))
                            .text_color(t.text_secondary)
                            .child(description),
                    ),
            )
            .children(page_action)
            .when(show_rescan, |header| {
                header.child(
                    outline_button("settings-rescan", t)
                        .map(|button| {
                            if detecting {
                                button.child(Spinner::new().xsmall().color(t.text_secondary))
                            } else {
                                button
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(hover))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        if this.detect_task.is_none() {
                                            this.detect(cx);
                                        }
                                    }))
                                    .child(
                                        Icon::new(IconName::RefreshCw)
                                            .size(px(13.))
                                            .text_color(t.text_secondary),
                                    )
                            }
                        })
                        .child(if detecting { "Scanning" } else { "Rescan" }),
                )
            })
            // The toolchains page puts Rescan where the close button goes;
            // Esc and the scrim still dismiss the sheet.
            .when(show_close, |header| {
                header.child(
                    div()
                        .id("settings-close")
                        .flex_none()
                        .size(px(30.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(SEG_RADIUS))
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss(cx)))
                        .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_secondary)),
                )
            })
    }

    fn render_content(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // The listing pages space their parts by 16px, label to card too;
        // Providers by 14 and Models & roles by 12 (their frames); the
        // settings pages and search results by 20.
        let gap = match self.page {
            _ if !self.query.is_empty() => 20.,
            SettingsPage::Toolchains
            | SettingsPage::Mcp
            | SettingsPage::DesktopDock
            | SettingsPage::Guards => 16.,
            SettingsPage::Providers => 14.,
            SettingsPage::Models => 12.,
            _ => 20.,
        };
        let mut content = v_flex()
            .id(ElementId::NamedInteger("settings-content".into(), self.content_generation))
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(px(gap))
            .py(px(22.))
            .px(px(30.))
            .child(self.render_header(t, cx));

        let mut index = 0;
        if !self.query.is_empty() {
            content = content.children(self.render_groups(&self.matches, true, &mut index, t, cx));
            if let Some(chains) = &self.toolchains {
                for ix in &self.chain_matches {
                    let card = self.render_chain(&chains[*ix], *ix, t, cx);
                    content = content.child(self.enter(card, &mut index, cx));
                }
            }
            if !self.mcp_matches.is_empty() {
                let rows = self.mcp_matches.iter().copied();
                let card = self.render_mcp_card(rows, &mut index, t, cx);
                content = content.child(section(section_label(SettingsPage::Mcp.title(), t), card));
            }
        } else if self.page == SettingsPage::Toolchains {
            match &self.toolchains {
                Some(chains) => {
                    for (ix, chain) in chains.iter().enumerate() {
                        let card = self.render_chain(chain, ix, t, cx);
                        content = content.child(self.enter(card, &mut index, cx));
                    }
                }
                None => content = content.child(page_status("Looking for toolchains…", true, t)),
            }
            // Every language's server, after the toolchains.
            content = content.child(self.enter(self.language_servers.clone(), &mut index, cx));
            // What builds do, after the tools they run with.
            let rows = self.page_rows();
            content = content.children(self.render_groups(&rows, false, &mut index, t, cx));
        } else if self.page == SettingsPage::Providers {
            content = content.child(self.providers.clone());
        } else if self.page == SettingsPage::Models {
            content = content.child(self.models.clone());
            // How agents behave, after which models they run on.
            let rows = self.page_rows();
            content = content.children(self.render_groups(&rows, false, &mut index, t, cx));
        } else if self.page == SettingsPage::DesktopDock {
            content = content.child(self.desktop_dock.clone());
        } else if self.page == SettingsPage::Guards {
            content = content.child(self.guards.clone());
            // What an unanswered pause does, after the guards that pause.
            let rows = self.page_rows();
            content = content.children(self.render_groups(&rows, false, &mut index, t, cx));
        } else if self.page == SettingsPage::Mcp {
            content = if !self.mcp_servers.is_empty() {
                content
                    .child(self.enter(self.render_mcp_note(t), &mut index, cx))
                    .child(self.render_mcp_card(0..self.mcp_servers.len(), &mut index, t, cx))
            } else if self.loading {
                content.child(page_status("Looking for MCP servers…", true, t))
            } else {
                content.child(page_status("No MCP server is set up yet.", false, t))
            };
        } else {
            let rows = self.page_rows();
            if self.page == SettingsPage::LiveShare {
                content = content.child(self.render_share_name(&mut index, t, cx));
            }
            content = content.children(self.render_groups(&rows, false, &mut index, t, cx));
            if self.page == SettingsPage::Appearance
                && let Some(graphics) = self.render_graphics(&mut index, t, cx)
            {
                content = content.child(graphics);
            }
        }

        content.overflow_y_scrollbar()
    }

    /// The rows of the page shown (indices into `ROWS`) that sit in its
    /// plain groups: all but the lean look's (`render_graphics`).
    fn page_rows(&self) -> Vec<usize> {
        (0..ROWS.len())
            .filter(|ix| ROWS[*ix].page == self.page && ROWS[*ix].setting != Setting::LeanLook)
            .collect()
    }

    /// The adapter dove draws on and, on a software one, the lean look's
    /// switch. `None` before a window has told which adapter it is.
    fn render_graphics(&self, index: &mut usize, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let graphics = lean::graphics(cx)?.clone();
        let about: &'static str = match (graphics.software, lean::is_on(cx)) {
            (false, _) => "The graphics card that draws dove.",
            (true, true) => {
                "Not a graphics card: Windows draws dove on the processor here, which is slow, \
                so the lean look is on."
            }
            (true, false) => {
                "Not a graphics card: Windows draws dove on the processor here, which is slow. \
                The lean look is off."
            }
        };
        let adapter = h_flex()
            .w_full()
            .py(px(12.))
            .px(px(16.))
            .items_center()
            .when(graphics.software, |row| row.border_b_1().border_color(t.border))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(ROW_TITLE_SIZE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(graphics.adapter.clone()),
                    )
                    .child(
                        div()
                            .text_size(t.row_size)
                            .line_height(px(18.))
                            .text_color(t.text_muted)
                            .child(about),
                    ),
            );
        let mut card = card(t).child(self.enter(adapter, index, cx));
        if graphics.software
            && let Some(ix) = ROWS.iter().position(|row| row.setting == Setting::LeanLook)
        {
            let row = self.render_row(ix, true, t, cx);
            card = card.child(self.enter(row, index, cx));
        }
        Some(section(section_label("Graphics", t), card))
    }

    /// Live Share › You: the name teammates see, typed in place.
    fn render_share_name(&self, index: &mut usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let row = h_flex()
            .w_full()
            .gap(px(20.))
            .py(px(12.))
            .px(px(16.))
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(ROW_TITLE_SIZE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child("Name"),
                    )
                    .child(
                        div()
                            .text_size(t.row_size)
                            .line_height(px(18.))
                            .text_color(t.text_muted)
                            .child(
                                "What teammates see. Your first name, lowercased, is your handle: their agents \
                                 reach yours as @hana/Flock. Empty: git's user.name.",
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(220.))
                    .h(px(SEARCH_HEIGHT))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(CONTROL_RADIUS))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.border)
                    .child(Input::new(&self.share_name).appearance(false).px_0().py_0().text_size(t.row_size)),
            );
        section(section_label("You", t), card(t).child(self.enter(row, index, cx)))
    }

    /// Cards of `rows` (indices into `ROWS`), one per consecutive group.
    fn render_groups(
        &self,
        rows: &[usize],
        with_page: bool,
        index: &mut usize,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut groups = Vec::new();
        let mut start = 0;
        while start < rows.len() {
            let first = &ROWS[rows[start]];
            let end = rows[start..]
                .iter()
                .position(|ix| ROWS[*ix].group != first.group || ROWS[*ix].page != first.page)
                .map_or(rows.len(), |len| start + len);
            let label: SharedString = if with_page {
                format!("{} · {}", first.page.title(), first.group).into()
            } else {
                first.group.into()
            };
            let mut card = card(t);
            for (n, ix) in rows[start..end].iter().enumerate() {
                let row = self.render_row(*ix, n + 1 == end - start, t, cx);
                card = card.child(self.enter(row, index, cx));
            }
            groups.push(section(section_label(label, t), card));
            start = end;
        }
        groups
    }

    fn render_row(&self, ix: usize, last: bool, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let spec = &ROWS[ix];
        let enabled = self.row_enabled(spec.setting);
        let held = held_by_system(spec.setting).or_else(|| held_by_lean(spec.setting).filter(|_| lean::is_on(cx)));
        let control = match spec.control {
            Control::Choice(labels) => self
                .render_choice(ix, labels, enabled, t, cx)
                .into_any_element(),
            Control::Switch => self.render_switch(ix, enabled, t, cx).into_any_element(),
        };
        h_flex()
            .w_full()
            .gap(px(20.))
            .py(px(12.))
            .px(px(16.))
            .items_center()
            .when(!last, |row| row.border_b_1().border_color(t.border))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(ROW_TITLE_SIZE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(spec.title),
                    )
                    .child(
                        div()
                            .text_size(t.row_size)
                            .line_height(px(18.))
                            .text_color(t.text_muted)
                            .child(spec.description),
                    )
                    .when_some(held, |text, held| {
                        text.child(
                            div()
                                .text_size(t.row_size)
                                .line_height(px(18.))
                                .text_color(t.text_secondary)
                                .child(held),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .child(control)
                    .with_spring(
                        ("settings-row-enabled", ix),
                        SpringAnimation::new(motion::spring_move()).to(enabled),
                        |control, phase| control.opacity(phase.interpolate_clamped(0.4, 1.)),
                    ),
            )
    }

    /// A segmented control whose highlight slides to the selected option.
    fn render_choice(
        &self,
        ix: usize,
        labels: &'static [&'static str],
        enabled: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let setting = ROWS[ix].setting;
        let selected = self.selected(setting, cx);
        let spans = self.segments[ix].clone().unwrap_or_else(|| Rc::from([]));
        let highlight = segment_highlight(t);
        let shadow = t.shadow.opacity(SEG_SHADOW_OPACITY);
        let thumb_spans = spans.clone();

        h_flex()
            .relative()
            .flex_none()
            .p(px(SEG_PAD))
            .gap(px(SEG_GAP))
            .rounded(px(CONTROL_RADIUS))
            .bg(t.raised_bg)
            .child(
                div()
                    .absolute()
                    .top(px(SEG_PAD))
                    .bottom(px(SEG_PAD))
                    .rounded(px(SEG_RADIUS))
                    .bg(highlight)
                    .shadow(vec![small_shadow(shadow, 3.)])
                    .with_spring(
                        ("settings-seg-thumb", ix),
                        SpringAnimation::new(motion::spring_move()).to(selected as f32),
                        move |thumb, position| {
                            let Some(last) = thumb_spans.len().checked_sub(1) else {
                                return thumb;
                            };
                            let position = position.clamp(0., last as f32);
                            let low = position.floor() as usize;
                            let high = (low + 1).min(last);
                            let fraction = position - low as f32;
                            let (left0, width0) = thumb_spans[low];
                            let (left1, width1) = thumb_spans[high];
                            thumb
                                .left(left0 + (left1 - left0) * fraction)
                                .w(width0 + (width1 - width0) * fraction)
                        },
                    ),
            )
            .children(labels.iter().enumerate().map(|(option, label)| {
                let active = option == selected;
                let width = spans.get(option).map_or(px(0.), |span| span.1);
                let hover_text = t.text_secondary;
                div()
                    .id(ElementId::NamedInteger("settings-seg".into(), (ix * 8 + option) as u64))
                    .relative()
                    .w(width)
                    .py(px(SEG_PAD_Y))
                    .flex()
                    .justify_center()
                    .text_size(t.row_size)
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { t.text } else { t.text_muted })
                    .when(enabled && !active, |segment| {
                        segment
                            .cursor_pointer()
                            .hover(move |style| style.text_color(hover_text))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.choose(setting, option, cx)
                            }))
                    })
                    .child(*label)
            }))
    }

    /// A toggle whose knob springs across and whose track eases to the accent.
    fn render_switch(&self, ix: usize, enabled: bool, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let setting = ROWS[ix].setting;
        let on = self.is_on(setting);
        let track_off = t.text_muted.opacity(0.45);
        let track_on = t.accent;
        let knob = knob_color(t);
        let shadow = t.shadow;
        let travel = TOGGLE_WIDTH - TOGGLE_KNOB - 2. * 2.;

        div()
            .id(("settings-switch", ix))
            .relative()
            .flex_none()
            .w(px(TOGGLE_WIDTH))
            .h(px(TOGGLE_HEIGHT))
            .rounded(px(TOGGLE_HEIGHT / 2.))
            .when(enabled, |track| {
                track
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.flip(setting, cx)))
            })
            .with_spring(
                ("settings-switch-knob", ix),
                SpringAnimation::new(motion::spring_move()).to(on),
                move |track, phase| {
                    track.bg(phase.interpolate_clamped(track_off, track_on)).child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(px(2. + travel * phase.0.clamp(0., 1.)))
                            .size(px(TOGGLE_KNOB))
                            .rounded_full()
                            .bg(knob)
                            .shadow(vec![small_shadow(shadow, 2.)]),
                    )
                },
            )
    }

    fn render_chain(&self, chain: &ChainView, ix: usize, t: &Tokens, cx: &App) -> impl IntoElement + use<> {
        let (pill_text, pill_color) = if chain.detected {
            (SharedString::new_static("detected"), t.status_done)
        } else {
            (SharedString::new_static("not found"), t.text_muted)
        };
        let last = chain.tools.len().saturating_sub(1);

        v_flex()
            .id(("settings-toolchain", ix))
            .w_full()
            .rounded(t.radius_popover)
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.border_strong)
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .h(px(TOOL_HEADER_HEIGHT))
                    .gap(px(10.))
                    .px(px(16.))
                    .bg(t.raised_bg.opacity(0.5))
                    .border_b_1()
                    .border_color(t.border)
                    .child(file_icon(&chain.icon, t.text, t).size(px(TOOL_ICON)))
                    .child(
                        div()
                            .text_size(px(TOOLCHAIN_NAME_SIZE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(chain.name.clone()),
                    )
                    .when_some(chain.headline.clone(), |header, headline| {
                        header.child(
                            div()
                                .text_size(t.row_size)
                                .text_color(t.text_secondary)
                                .child(headline),
                        )
                    })
                    .child(div().flex_1())
                    .child(status_pill(pill_text, pill_color, t)),
            )
            .children(chain.tools.iter().enumerate().map(|(n, tool)| {
                h_flex()
                    .w_full()
                    .h(px(TOOL_ROW_HEIGHT))
                    .gap(px(12.))
                    .px(px(16.))
                    .when(n != last, |row| row.border_b_1().border_color(t.border))
                    .child(
                        div()
                            .flex_none()
                            .w(px(TOOL_ROLE_WIDTH))
                            .text_size(t.row_size)
                            .text_color(t.text_muted)
                            .child(tool.role),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(t.ui_size)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if tool.found { t.text } else { t.text_muted })
                            .child(tool.label.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .line_height(relative(MONO_LINE_HEIGHT))
                            .text_size(t.status_size)
                            .text_color(t.text_muted)
                            .child(tool.location.clone()),
                    )
                    .when_some(tool.server.as_ref(), |row, server| {
                        let (text, color) = if !tool.found {
                            ("missing", t.text_muted)
                        } else {
                            match lsp::program_status(server, cx) {
                                None => ("idle", t.text_muted),
                                Some(status) => {
                                    let color = match status {
                                        lsp::ServerStatus::Running => t.status_done,
                                        lsp::ServerStatus::Failed(_) | lsp::ServerStatus::Missing => t.danger,
                                        lsp::ServerStatus::Stopped => t.text_muted,
                                        _ => t.warning,
                                    };
                                    (status.label(), color)
                                }
                            }
                        };
                        row.child(div().flex_1())
                            .child(status_pill(SharedString::new_static(text), color, t))
                    })
            }))
    }

    /// "Found 3 servers in ~/.claude.json and .mcp.json".
    fn render_mcp_note(&self, t: &Tokens) -> impl IntoElement + use<> {
        h_flex()
            .w_full()
            .gap(px(10.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(MCP_BANNER_RADIUS))
            .bg(t.raised_bg)
            .child(
                Icon::new(IconName::Sparkles)
                    .size(px(MCP_BANNER_ICON))
                    .text_color(t.accent),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(t.row_size)
                    .text_color(t.text)
                    .child(self.mcp_note.clone()),
            )
    }

    /// The servers card: `rows` are indices into `mcp_servers`.
    fn render_mcp_card(
        &self,
        rows: impl ExactSizeIterator<Item = usize>,
        index: &mut usize,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = rows.len();
        let mut body = card(t).flex_none();
        for (n, ix) in rows.enumerate() {
            let row = self.render_mcp_server(ix, n + 1 == count, t, cx);
            body = body.child(self.enter(row, index, cx));
        }
        body
    }

    fn render_mcp_server(&self, ix: usize, last: bool, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let server = &self.mcp_servers[ix];
        let (scope_icon, scope_label) = match server.scope {
            McpScope::Global => (IconName::Globe, "Global"),
            McpScope::Project => (IconName::Folder, "Project"),
        };

        // "figcraft  [http]  (globe) Global" over its URL or command line.
        let title = h_flex()
            .min_w_0()
            .gap(px(8.))
            .child(
                div()
                    .flex_none()
                    .text_size(px(ROW_TITLE_SIZE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(server.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(7.))
                    .py(px(1.))
                    .rounded(px(MCP_TAG_RADIUS))
                    .bg(t.raised_bg)
                    .font_family(t.mono_font.clone())
                    .line_height(relative(MONO_LINE_HEIGHT))
                    .text_size(t.chip_size)
                    .text_color(t.text_secondary)
                    .child(server.kind),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(4.))
                    .child(
                        Icon::new(scope_icon)
                            .size(px(MCP_SCOPE_ICON))
                            .text_color(t.text_muted),
                    )
                    .child(
                        div()
                            .text_size(t.status_size)
                            .text_color(t.text_muted)
                            .child(scope_label),
                    ),
            );

        // Remote servers Flock runs: their status, and Sign in or Sign out.
        let auth = self.mcp_auth_for(server);
        let busy = self.mcp_action.as_ref().is_some_and(|action| *action.server() == server.name);
        let (pill, link) = auth.map(mcp_row_state).unwrap_or((None, None));
        let pill = match &self.mcp_error {
            Some((name, error)) if *name == server.name => Some((error.clone(), Tone::Danger)),
            _ => pill,
        };
        let pill = pill.map(|(text, tone)| {
            let color = match tone {
                Tone::Done => t.status_done,
                Tone::Warning => t.warning,
                Tone::Danger => t.danger,
                Tone::Muted => t.text_muted,
            };
            div().flex_none().max_w(px(MCP_STATUS_MAX)).child(status_pill(text, color, t))
        });
        let name = server.name.clone();
        let link = link.filter(|_| !busy).map(|link| {
            let label = match link {
                McpLink::SignIn => "Sign in",
                McpLink::SignOut => "Sign out",
                McpLink::Allow => "Allow",
                McpLink::Retry => "Retry",
            };
            div()
                .id(("settings-mcp-sign-in", ix))
                .flex_none()
                .cursor_pointer()
                .hover(|style| style.opacity(0.75))
                .text_size(px(META_SIZE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.accent)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| match link {
                    McpLink::SignIn => this.mcp_sign_in(name.clone(), window, cx),
                    McpLink::SignOut => this.mcp_sign_out(name.clone(), cx),
                    McpLink::Allow => this.mcp_allow(name.clone(), cx),
                    McpLink::Retry => this.mcp_retry(name.clone(), cx),
                }))
                .child(label)
        });
        let spinner = busy.then(|| Spinner::new().xsmall().color(t.text_secondary));
        let strip = match &self.mcp_action {
            Some(McpAction::SignIn { server: signing, url, prompt, .. }) if *signing == server.name => {
                let message = prompt
                    .clone()
                    .unwrap_or_else(|| "Finish signing in in the browser that just opened.".into());
                let hover = t.hover_bg;
                let cancel = outline_button("settings-mcp-cancel", t)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel_mcp_sign_in(cx);
                    }))
                    .child("Cancel");
                let field = prompt.is_some().then_some(&self.mcp_field);
                Some(login::strip(message, field, url.clone(), MCP_STRIP_INDENT, cancel, t))
            }
            _ => None,
        };

        let row = h_flex()
            .w_full()
            .gap(px(12.))
            .py(px(11.))
            .px(px(16.))
            .items_center()
            .child(
                div()
                    .flex_none()
                    .size(px(MCP_TILE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(MCP_TILE_RADIUS))
                    .bg(t.raised_bg)
                    .child(Icon::new(IconName::Plug).size(px(MCP_ICON)).text_color(t.text_secondary)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(title)
                    .child(
                        div()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .line_height(relative(MONO_LINE_HEIGHT))
                            .text_size(t.status_size)
                            .text_color(t.text_muted)
                            .child(server.transport.clone()),
                    ),
            )
            .children(pill)
            .children(spinner)
            .children(link)
            .child(mcp_source_stack(server, t))
            .when(server.config_path.is_some(), |row| {
                row.child(
                    div()
                        .id(("settings-mcp-edit", ix))
                        .flex_none()
                        .cursor_pointer()
                        .hover(|style| style.opacity(0.75))
                        .text_size(px(META_SIZE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.accent)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.edit_mcp(ix, cx)))
                        .child("Edit"),
                )
            });
        v_flex()
            .w_full()
            .when(!last, |item| item.border_b_1().border_color(t.border))
            .child(row)
            .children(strip)
    }

    /// `element` fading and lifting in as the `index`th item of the content.
    fn enter(&self, element: impl IntoElement, index: &mut usize, cx: &App) -> AnyElement {
        let delay = motion::stagger(*index, cx);
        let total = (delay + motion::duration(ROW_IN, cx)).max(Duration::from_millis(1));
        let id = ElementId::NamedInteger(
            "settings-enter".into(),
            (self.content_generation << 16) | *index as u64,
        );
        *index += 1;
        div()
            .relative()
            .flex_none()
            .w_full()
            .child(element)
            .with_animation(id, Animation::new(total), move |wrapper, t| {
                let t = motion::delayed(t, delay, total);
                let eased = 1. - (1. - t).powi(5);
                wrapper.opacity(eased).top(px(ROW_LIFT * (1. - eased)))
            })
            .into_any_element()
    }
}

impl Render for SettingsSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.restore_pending && self.visibility != Visibility::Open {
            self.restore_pending = false;
            if let Some(previous) = self.restore_focus.take() {
                let own = self.focus_handle.clone();
                window.defer(cx, move |window, cx| {
                    if own.contains_focused(window, cx) {
                        previous.focus(window, cx);
                    }
                });
            }
        }
        if self.visibility == Visibility::Hidden {
            return div().into_any_element();
        }

        let t = tokens(cx);
        let open = self.visibility == Visibility::Open;
        let viewport = window.viewport_size();
        let margin = px(SHEET_MARGIN * 2.);
        let width = t.settings_sheet_width.min(viewport.width - margin).max(px(0.));
        let height = t.settings_sheet_height.min(viewport.height - margin).max(px(0.));

        let sheet = h_flex()
            .id("settings-sheet")
            .relative()
            .w(width)
            .h(height)
            .rounded(t.radius_sheet)
            .backdrop_blur(t.sheet_blur)
            .bg(t.sheet_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.sheet_shadows())
            .overflow_hidden()
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .line_height(relative(LINE_HEIGHT))
            .when(open, |sheet| sheet.occlude())
            .child(self.render_sidebar(&t, cx))
            .child(self.render_content(&t, cx));

        let (rise, rise_from, spring) = if open {
            (px(0.), px(RISE_FROM), motion::spring_pop())
        } else {
            (px(RISE_FROM / 2.), px(0.), motion::spring_move())
        };
        let sheet = sheet.with_spring(
            ("settings-rise", self.generation),
            SpringAnimation::new(spring).to(rise).from(rise_from),
            |sheet, top| sheet.top(top),
        );

        let fade = motion::duration(if open { FADE_IN } else { FADE_OUT }, cx).max(Duration::from_millis(1));
        div()
            .id("settings-overlay")
            .absolute()
            .inset_0()
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .id("settings-scrim")
                    .absolute()
                    .inset_0()
                    // Blurs the workspace; fades with the overlay, so a
                    // closed sheet (opacity 0) draws no blur.
                    .backdrop_blur(t.scrim_blur)
                    .bg(t.scrim)
                    .when(open, |scrim| {
                        scrim.occlude().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| this.dismiss(cx)),
                        )
                    }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(sheet),
            )
            .with_animation(
                ("settings-fade", self.generation),
                Animation::new(fade),
                move |overlay, t| {
                    let eased = 1. - (1. - t).powi(5);
                    overlay.opacity(if open { eased } else { 1. - eased })
                },
            )
            .into_any_element()
    }
}

/// The background of the selected segment.
fn segment_highlight(t: &Tokens) -> Hsla {
    if t.dark { t.hover_bg } else { t.panel_bg }
}

/// The toggle knob: always the light ink.
fn knob_color(t: &Tokens) -> Hsla {
    if t.dark { t.text } else { t.on_primary }
}

fn small_shadow(color: Hsla, blur: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(1.)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// Whether a setting has a row to find: the lean look's only where a
/// software adapter draws dove.
fn row_shown(setting: Setting, cx: &App) -> bool {
    setting != Setting::LeanLook || lean::graphics(cx).is_some_and(|graphics| graphics.software)
}

/// Whether an edit that would conflict with a teammate's change waits for
/// the user (Flock's `guards.teamAskFirst`).
fn team_ask_first() -> bool {
    dove_agents::native::agent_dir().is_some_and(|dir| dove_agent::guards::team_ask_first(&dir))
}

/// How long an unanswered guard pause waits before it goes on (Flock's
/// `guards.autoContinue`; `None`: until answered).
fn guard_auto_continue() -> Option<Duration> {
    match dove_agents::native::agent_dir() {
        Some(dir) => dove_agent::guards::auto_continue(&dir),
        None => Some(dove_agent::guards::AUTO_CONTINUE),
    }
}

/// What a row says when the system holds its setting: Material is Solid on
/// Windows 10 (`Material::on_this_system`), and can't be changed there.
fn held_by_system(setting: Setting) -> Option<&'static str> {
    (setting == Setting::Material && !settings::translucency_available())
        .then_some("Solid on Windows 10: a blurred window lags behind the mouse there while you move it.")
}

/// What a row says while the lean look (`crate::lean`) holds its setting:
/// the window opaque and nothing moving, whatever the setting says. The
/// setting can still be changed, for a session without the lean look.
fn held_by_lean(setting: Setting) -> Option<&'static str> {
    match setting {
        Setting::Material => Some("The lean look keeps the window Solid for now (Graphics, below)."),
        Setting::SmoothCaret | Setting::SmoothScroll | Setting::TypingAnimation => {
            Some("Off for now: the lean look holds all motion (Graphics, below).")
        }
        _ => None,
    }
}

/// The rounded, bordered card rows sit in.
fn card(t: &Tokens) -> Div {
    v_flex()
        .w_full()
        .rounded(t.radius_popover)
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .overflow_hidden()
}

/// A card under its label.
fn section(header: impl IntoElement, body: impl IntoElement) -> AnyElement {
    v_flex()
        .flex_none()
        .w_full()
        .gap(px(8.))
        .child(header)
        .child(body)
        .into_any_element()
}

/// The muted label over a card.
fn section_label(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .text_size(t.row_size)
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text_muted)
        .child(text.into())
}

/// A dot and a word on a faint tile of `color`: "detected", "signed in".
fn status_pill(text: SharedString, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .min_w_0()
        .gap(px(5.))
        .px(px(8.))
        .py(px(1.))
        .rounded_full()
        .bg(color.opacity(0.133))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(div().min_w_0().truncate().text_size(t.chip_size).text_color(color).child(text))
}

/// The tools whose configs declare a server: overlapping logos, each in a
/// ring of the card's colour, the rest behind a `+N` circle.
fn mcp_source_stack(server: &McpView, t: &Tokens) -> Div {
    let slot = |n: usize| {
        div()
            .flex_none()
            .size(px(MCP_SOURCE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border(px(MCP_SOURCE_RING))
            .border_color(t.panel_bg)
            .when(n > 0, |slot| slot.ml(px(-MCP_SOURCE_OVERLAP)))
    };
    let logo = px(MCP_SOURCE - 2. * MCP_SOURCE_RING);
    h_flex()
        .flex_none()
        .children(server.sources.iter().take(MCP_MAX_SOURCES).enumerate().map(|(n, source)| {
            slot(n).child(match &source.flock {
                Some(info) => agent_logo(info, logo, t),
                None => div()
                    .size(logo)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(t.accent_tint)
                    .text_color(t.accent)
                    .text_size(logo * 0.4)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(source.initials.clone())
                    .into_any_element(),
            })
        }))
        .when_some(server.more.clone(), |stack, more| {
            stack.child(
                slot(MCP_MAX_SOURCES).bg(t.raised_bg).child(
                    div()
                        .text_size(px(MCP_SOURCE_MORE_SIZE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_secondary)
                        .child(more),
                ),
            )
        })
}

/// A small bordered button (Rescan, Cancel); callers add the icon, label
/// and click.
fn outline_button(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(6.))
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .text_size(t.row_size)
        .text_color(t.text)
}

/// A page's centred loading or empty state.
fn page_status(text: &'static str, loading: bool, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .py(px(40.))
        .justify_center()
        .gap(px(10.))
        .text_size(t.ui_size)
        .text_color(t.text_muted)
        .when(loading, |status| status.child(Spinner::new().small().color(t.text_muted)))
        .child(text)
}

/// `command args...` with the command's home directory shortened to `~`.
fn command_line(command: &Path, args: &[String]) -> String {
    let mut line = home_relative(command).to_string();
    for arg in args {
        line.push(' ');
        line.push_str(arg);
    }
    line
}

/// The project folder Flock's MCP configs are read for.
fn project_root(cx: &App) -> Option<PathBuf> {
    cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf())
}

/// Remote servers only Flock's own configs list (its `mcp.json` files) get
/// a row of their own with Flock in the stack, so they can be signed in to.
/// They have no Edit: their config isn't known.
fn add_flock_servers(views: &mut Vec<McpView>, auth: &[McpServerAuth], flock: Option<&AgentInfo>) {
    for server in auth {
        let Some(url) = &server.url else { continue };
        if views.iter().any(|view| view.kind == "http" && *view.name == *server.name) {
            continue;
        }
        views.push(McpView {
            name: server.name.clone().into(),
            kind: "http",
            transport: url.clone().into(),
            scope: McpScope::Global,
            sources: vec![McpSource::new(native::NAME, flock.cloned())],
            more: None,
            config_path: None,
            haystack: format!("{} http {url} global {}", server.name, native::NAME).to_lowercase(),
        });
    }
}

/// One view per MCP server, in scan order: a server with the same name,
/// transport and scope in several tools' configs is one row listing all of
/// them. Also the banner over them: "Found 3 servers in ~/.claude.json and
/// .mcp.json".
fn mcp_views(servers: &[McpServer], root: Option<&Path>) -> (Vec<McpView>, SharedString) {
    let mut views: Vec<McpView> = Vec::new();
    // The first server of each view, to match the rest against.
    let mut firsts: Vec<&McpServer> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    for server in servers {
        let same = |first: &&McpServer| {
            first.name == server.name && first.transport == server.transport && first.scope == server.scope
        };
        let ix = match firsts.iter().position(same) {
            Some(ix) => ix,
            None => {
                let (kind, transport) = match &server.transport {
                    McpTransport::Stdio { command, args } => ("stdio", command_line(Path::new(command), args)),
                    McpTransport::Http { url } => ("http", url.clone()),
                };
                let scope = match server.scope {
                    McpScope::Global => "global",
                    McpScope::Project => "project",
                };
                let haystack = format!("{} {kind} {transport} {scope}", server.name).to_lowercase();
                firsts.push(server);
                views.push(McpView {
                    name: server.name.to_string().into(),
                    kind,
                    transport: transport.into(),
                    scope: server.scope,
                    sources: Vec::new(),
                    more: None,
                    config_path: Some(server.config.clone()),
                    haystack,
                });
                views.len() - 1
            }
        };
        let file = config_label(&server.config, root);
        let view = &mut views[ix];
        view.haystack.push(' ');
        view.haystack.push_str(&file.to_lowercase());
        if !view.sources.iter().any(|source| source.name == server.source) {
            view.haystack.push(' ');
            view.haystack.push_str(&server.source.to_lowercase());
            view.sources.push(McpSource::new(server.source, None));
        }
        if !files.contains(&file) {
            files.push(file);
        }
    }
    for view in &mut views {
        let extra = view.sources.len().saturating_sub(MCP_MAX_SOURCES);
        view.more = (extra > 0).then(|| format!("+{extra}").into());
    }

    let servers = match views.len() {
        1 => "1 server".to_string(),
        count => format!("{count} servers"),
    };
    let files = match files.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    (views, format!("Found {servers} in {files}").into())
}

/// A config file as the banner names it: project files relative to the
/// project (`.mcp.json`), the rest home-relative (`~/.claude.json`).
fn config_label(config: &Path, root: Option<&Path>) -> String {
    match root.and_then(|root| config.strip_prefix(root).ok()) {
        Some(rest) => rest.to_string_lossy().into_owned(),
        None => home_relative(config).to_string(),
    }
}

/// A key chip, as in the search field's shortcut.
fn kbd(label: SharedString, t: &Tokens) -> impl IntoElement + use<> {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .line_height(relative(MONO_LINE_HEIGHT))
        .text_size(px(KBD_SIZE))
        .text_color(t.text_secondary)
        .child(label)
}

/// `(left, width)` of each option of a segmented control inside its track,
/// measured from the labels' text so the highlight can slide between them.
fn measure_segments(labels: &[&str], window: &Window, t: &Tokens) -> Rc<[(Pixels, Pixels)]> {
    let label_font = Font {
        weight: FontWeight::MEDIUM,
        ..font(t.ui_font.clone())
    };
    let mut left = px(SEG_PAD);
    labels
        .iter()
        .map(|label| {
            let run = TextRun {
                len: label.len(),
                font: label_font.clone(),
                color: t.text,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text_width = window
                .text_system()
                .shape_line(SharedString::from(*label), t.row_size, &[run], None)
                .width();
            let width = px(f32::from(text_width).ceil() + 2. * SEG_PAD_X);
            let span = (left, width);
            left += width + px(SEG_GAP);
            span
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    fn remote(signed_in: bool, status: Option<McpStatus>) -> McpServerAuth {
        McpServerAuth { name: "apollo".into(), url: Some("https://mcp.apollo.io/mcp".into()), signed_in, status, needs_approval: None }
    }

    #[test]
    fn the_keys_row_offers_every_preset_in_order() {
        let row = ROWS.iter().find(|row| row.setting == Setting::Keymap).expect("a Keys row");
        let Control::Choice(labels) = row.control else { panic!("Keys is a choice") };
        let presets: Vec<&str> = Keymap::ALL.iter().map(|keymap| keymap.label()).collect();
        assert_eq!(labels, presets.as_slice());
    }

    #[test]
    fn mcp_rows_say_where_a_remote_server_stands() {
        let state = |auth: McpServerAuth| {
            let (pill, link) = mcp_row_state(&auth);
            (pill.map(|(text, tone)| (text.to_string(), tone)), link)
        };
        assert_eq!(
            state(remote(false, Some(McpStatus::NeedsSignIn))),
            (Some(("Needs sign-in".into(), Tone::Warning)), Some(McpLink::SignIn))
        );
        assert_eq!(state(remote(true, Some(McpStatus::Connected))), (Some(("Connected".into(), Tone::Done)), Some(McpLink::SignOut)));
        assert_eq!(state(remote(true, None)), (Some(("Signed in".into(), Tone::Done)), Some(McpLink::SignOut)));
        assert_eq!(state(remote(false, None)), (None, Some(McpLink::SignIn)));
        // A server that connects without a login has nothing to sign in to.
        assert_eq!(state(remote(false, Some(McpStatus::Connected))), (Some(("Connected".into(), Tone::Done)), None));
        assert_eq!(
            state(remote(false, Some(McpStatus::Failed("the server refused the token".into())))),
            (Some(("Error: the server refused the token".into(), Tone::Danger)), Some(McpLink::SignIn))
        );
        // A project's local server waiting for approval offers Allow, and nothing once allowed.
        let local = |needs_approval: Option<&str>, status| McpServerAuth {
            name: "tools".into(),
            url: None,
            signed_in: false,
            status,
            needs_approval: needs_approval.map(str::to_owned),
        };
        assert_eq!(state(local(Some("node server.js"), None)), (Some(("Needs your approval".into(), Tone::Warning)), Some(McpLink::Allow)));
        assert_eq!(state(local(None, Some(McpStatus::Connected))), (Some(("Connected".into(), Tone::Done)), None));
    }

    #[test]
    fn servers_only_flock_lists_get_their_own_row() {
        let mut views = Vec::new();
        let local = McpServerAuth { name: "figcraft".into(), url: None, signed_in: false, status: None, needs_approval: None };
        add_flock_servers(&mut views, &[remote(false, None), local], None);
        assert_eq!(views.len(), 1);
        assert_eq!((&*views[0].name, views[0].kind, views[0].config_path.is_none()), ("apollo", "http", true));
        assert_eq!(views[0].sources.iter().map(|source| source.name).collect::<Vec<_>>(), [native::NAME]);
        // Already listed (another tool's config has it): no second row.
        add_flock_servers(&mut views, &[remote(true, None)], None);
        assert_eq!(views.len(), 1);
    }

    fn declared(source: &'static str, config: &str) -> McpServer {
        McpServer {
            name: "figcraft".into(),
            source,
            config: PathBuf::from(config),
            scope: McpScope::Global,
            transport: McpTransport::Http { url: "https://mcp.figcraft.dev/mcp".into() },
        }
    }

    #[test]
    fn a_server_in_several_configs_is_one_row_naming_each_tool() {
        let servers = [
            declared("Claude Code", "/home/me/.claude.json"),
            declared("Codex", "/home/me/.codex/config.toml"),
            declared("Claude Code", "/home/me/.claude/settings.json"),
        ];
        let (views, _) = mcp_views(&servers, None);
        assert_eq!(views.len(), 1);
        let sources: Vec<(&str, &str)> =
            views[0].sources.iter().map(|source| (source.name, &*source.initials)).collect();
        assert_eq!(sources, [("Claude Code", "C"), ("Codex", "C")]);
        assert!(views[0].sources.iter().all(|source| source.flock.is_none()));
        assert!(views[0].haystack.contains("codex"));
        assert!(views[0].more.is_none());
    }
}
