//! The dockable panes ("blocks"): explorer, files (code and markdown),
//! terminals, agents, the git panel, the build log,
//! problems, the test explorer and its result pane, and the welcome screen.
//!
//! Each pane implements gpui-component's `Panel` traits. Dove's dock chrome
//! ([`skin`]) draws every pane as an island with a header built from the
//! pane's title, meta and toolbar, and the dock persists it through `dump`
//! and the builders registered in [`register`].

pub mod agent;
pub mod agents_panel;
pub mod build;
pub mod changes_view;
pub(crate) mod common;
pub mod debug;
pub mod diff_surface;
pub mod disasm;
pub mod explorer;
pub mod file;
pub mod flow;
pub mod git;
pub(crate) mod image_view;
pub(crate) mod line_fade;
pub mod orchestration;
pub mod output;
pub mod problems;
pub mod profiler;
pub mod pull_requests;
pub(crate) mod review;
pub mod sidebar;
pub mod skin;
pub mod terminal;
pub mod tests;
pub(crate) mod thought_view;
pub(crate) mod tool_output;
pub mod welcome;

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use dove_git::ChangeKind;
use gpui_kit::assets::IconName;
use gpui_kit::base::{Interpolate, Transition, transition};
use gpui_kit::component::{
    Icon,
    dock::{PanelInfo, PanelState, panel_handle, register_panel},
};
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::{
    motion,
    project::Project,
    theme::{FileGlyph, Tokens},
    workspace::Workspace,
};

/// How long hovers take to ease in and out (before the pace scales it).
pub(crate) const HOVER_EASE: Duration = Duration::from_millis(120);
/// How long selection, the active tab and the focus ring take to ease.
pub(crate) const SELECT_EASE: Duration = Duration::from_millis(180);

thread_local! {
    /// One transition policy per resolved duration, so easing a value on the
    /// render path clones an `Rc` instead of allocating a new easing curve.
    static POLICIES: RefCell<Vec<(Duration, Transition)>> = const { RefCell::new(Vec::new()) };
}

fn policy(duration: Duration) -> Transition {
    POLICIES.with(|policies| {
        let mut policies = policies.borrow_mut();
        if let Some((_, policy)) = policies.iter().find(|(d, _)| *d == duration) {
            return policy.clone();
        }
        let policy = Transition::new(duration);
        policies.push((duration, policy.clone()));
        policy
    })
}

/// `target`, eased over `base` (scaled by the pace setting) from wherever the
/// value was when the target last changed. State lives under `id` in the
/// element tree being rendered.
pub(crate) fn ease<T: Interpolate + PartialEq + 'static>(id: ElementId, target: T, base: Duration, window: &mut Window, cx: &mut App) -> T {
    transition(id, target, policy(motion::duration(base, cx)), window, cx)
}

/// A transition key that allocates nothing: a static channel name and a number.
pub(crate) fn ease_id(channel: &'static str, key: u64) -> ElementId {
    ElementId::NamedInteger(SharedString::new_static(channel), key)
}

/// `from` blended towards `to` by `amount` (0..=1), in RGB so unrelated hues
/// don't swing through the colour wheel.
pub(crate) fn mix(from: Hsla, to: Hsla, amount: f32) -> Hsla {
    if amount <= 0. {
        return from;
    }
    if amount >= 1. {
        return to;
    }
    let (a, b) = (from.to_rgb(), to.to_rgb());
    let lerp = |x: f32, y: f32| x + (y - x) * amount;
    Rgba { r: lerp(a.r, b.r), g: lerp(a.g, b.g), b: lerp(a.b, b.b), a: lerp(a.a, b.a) }.into()
}

/// What every pane needs from the workspace.
#[derive(Clone)]
pub struct PaneDeps {
    pub project: Entity<Project>,
    pub workspace: WeakEntity<Workspace>,
}

impl Global for PaneDeps {}

/// Whether the window in front has a project open (not the empty window).
pub fn project_open(cx: &App) -> bool {
    cx.try_global::<PaneDeps>().is_some_and(|deps| !deps.project.read(cx).is_none())
}

/// One of a pane's own tools: an item at the top of its editor group's ⋯
/// menu while it is the active tab. Built once per pane, so opening the
/// menu allocates no tools.
pub(crate) struct Tool {
    pub icon: IconName,
    /// The menu item's label.
    pub label: &'static str,
    /// For an on/off tool: whether it is on, read as the menu opens.
    pub checked: Option<fn() -> bool>,
    pub run: Box<dyn Fn(&mut Window, &mut App)>,
}

/// A pane's tools, top to bottom.
pub(crate) type Tools = Rc<[Tool]>;

/// The tools of the pane `view`, if it is one that has any (the
/// disassembly's reload, the Flow card's copy link).
pub(crate) fn tools_of(view: &AnyView, cx: &App) -> Option<Tools> {
    if let Ok(asm) = view.clone().downcast::<disasm::asm::AsmPanel>() {
        Some(asm.read(cx).tools().clone())
    } else if let Ok(card) = view.clone().downcast::<flow::FlowCardPanel>() {
        Some(card.read(cx).tools().clone())
    } else if let Ok(lead) = view.clone().downcast::<orchestration::lead::LeadPanel>() {
        Some(lead.read(cx).tools().clone())
    } else if let Ok(workers) = view.clone().downcast::<orchestration::workers::WorkersPanel>() {
        Some(workers.read(cx).tools().clone())
    } else if let Ok(needs) = view.clone().downcast::<orchestration::needs::NeedsPanel>() {
        Some(needs.read(cx).tools().clone())
    } else {
        None
    }
}

/// Persisted state of a file pane.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileState {
    pub path: PathBuf,
    #[serde(default)]
    pub rendered: bool,
}

/// Persisted state of a terminal pane.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TerminalState {
    pub cwd: Option<PathBuf>,
    /// The persistence daemon's block this pane shows, reattached on restore.
    #[serde(default)]
    pub session: Option<u64>,
    /// The build of the daemon that owns the block (see `remote::daemon`).
    #[serde(default)]
    pub daemon: Option<String>,
    /// The grid's `(columns, lines)`, so replayed scrollback lays out as it was.
    #[serde(default)]
    pub size: Option<(u16, u16)>,
    /// The shell chosen from + (name, program, arguments), started again
    /// on restore; none for the default shell.
    #[serde(default)]
    pub shell: Option<(String, String, Vec<String>)>,
}

pub(crate) fn panel_state(name: &'static str, info: &impl Serialize) -> PanelState {
    let mut state = PanelState::new(name);
    state.info = PanelInfo::panel(serde_json::to_value(info).unwrap_or_default());
    state
}

fn read_info<T: for<'de> Deserialize<'de>>(info: &PanelInfo) -> Option<T> {
    match info {
        PanelInfo::Panel(value) => serde_json::from_value(value.clone()).ok(),
        _ => None,
    }
}

/// Register builders so persisted layouts can be restored.
///
/// They read [`PaneDeps`], which the workspace installs before loading a layout.
pub fn register(cx: &mut App) {
    sidebar::register(cx);
    agents_panel::register(cx);
    output::register(cx);
    terminal::bind_keys(cx);
    terminal::prefs::init(cx);
    register_panel(cx, git::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| git::GitPanel::new(deps, window, cx)))
    });
    flow::register(cx);
    profiler::register(cx);
    disasm::register(cx);
    register_panel(cx, welcome::PANEL_NAME, |_, _, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| welcome::WelcomePanel::new(deps, cx)))
    });
    register_panel(cx, crate::kit::preview::PANEL_NAME, |_, window, cx| {
        panel_handle(cx.new(|cx| crate::kit::preview::ComponentPreviewPanel::new(window, cx)))
    });
    register_panel(cx, file::PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let state = read_info::<FileState>(context.info()).unwrap_or(FileState { path: PathBuf::new(), rendered: false });
        panel_handle(cx.new(|cx| file::FilePanel::restored(deps, state.path, state.rendered, window, cx)))
    });
    register_panel(cx, terminal::PANEL_NAME, |context, _window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let state = read_info::<TerminalState>(context.info()).unwrap_or_default();
        let cwd = state
            .cwd
            .filter(|cwd| cwd.is_dir() || crate::remote::is_remote(cwd))
            .unwrap_or_else(|| deps.project.read(cx).root().to_path_buf());
        let shell = state.shell.map(|(name, program, args)| terminal::Shell { name: name.into(), program, args });
        panel_handle(cx.new(|cx| terminal::TerminalPanel::restored(deps, cwd, state.session, state.daemon, state.size, shell, cx)))
    });
    register_panel(cx, problems::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| problems::ProblemsPanel::new(deps, window, cx)))
    });
    register_panel(cx, crate::live_share::panel::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| crate::live_share::panel::TeamPanel::new(deps, window, cx)))
    });
    register_panel(cx, build::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| build::BuildPanel::new(deps, window, cx)))
    });
    register_panel(cx, tests::explorer::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| tests::explorer::TestsPanel::new(deps, window, cx)))
    });
    register_panel(cx, tests::detail::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| tests::detail::TestDetailPanel::new(deps, window, cx)))
    });
    // Tool calls don't outlive dove: a restored output pane removes itself.
    register_panel(cx, tool_output::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| tool_output::ToolOutputPanel::orphan(deps, window, cx)))
    });
    register_panel(cx, thought_view::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| thought_view::ThoughtPanel::orphan(deps, window, cx)))
    });
    // A tab of the agent watch view dove no longer has, in a layout saved
    // before it went, removes itself the same way.
    register_panel(cx, "dove.watch", |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| tool_output::ToolOutputPanel::orphan(deps, window, cx)))
    });
    // A git change comes back as it was; an agent's change cannot be named
    // in a layout, so its pane comes back on the working tree.
    register_panel(cx, changes_view::PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let open = read_info::<changes_view::OpenChanges>(context.info())
            .unwrap_or(changes_view::OpenChanges { source: changes_view::Source::WorkingTree, root: None });
        panel_handle(cx.new(|cx| changes_view::ChangesView::git(deps, open, window, cx)))
    });
    diff_surface::register(cx);
    review::register(cx);
    orchestration::register(cx);
    pull_requests::register(cx);
}

/// The icon for a file from the theme's file-type table, coloured with the
/// file type's brand colour or `fallback`.
pub fn file_icon(path: &Path, fallback: Hsla, t: &Tokens) -> Icon {
    let (glyph, color) = t.file_icon(path);
    let icon = match glyph {
        FileGlyph::Brand(asset) => Icon::default().path(asset),
        FileGlyph::Lucide(name) => Icon::new(name),
    };
    icon.text_color(color.unwrap_or(fallback))
}

/// The colour a git change is drawn in.
pub fn git_color(kind: ChangeKind, t: &Tokens) -> Hsla {
    match kind {
        ChangeKind::Added | ChangeKind::Untracked => t.git_added,
        ChangeKind::Modified | ChangeKind::Renamed | ChangeKind::TypeChange => t.git_modified,
        ChangeKind::Deleted => t.git_deleted,
        ChangeKind::Conflicted => t.git_conflict,
    }
}

/// `path` with the home directory shortened to `~`.
pub fn home_relative(path: &Path) -> SharedString {
    if let Some(home) = dove_home::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        let rest = rest.to_string_lossy();
        if rest.is_empty() {
            return "~".into();
        }
        return format!("~{}{}", std::path::MAIN_SEPARATOR, rest).into();
    }
    path.to_string_lossy().into_owned().into()
}

/// The editor language for a path, by extension (names gpui-component knows).
pub fn language_for(path: &Path) -> &'static str {
    let name = path.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name == "makefile" {
        return "make";
    }
    if name == "cargo.lock" {
        return "toml";
    }
    if name == "cmakelists.txt" {
        return "cmake";
    }
    let extension = path.extension().map(|extension| extension.to_string_lossy().to_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "py" | "pyi" => "python",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "md" | "markdown" | "mdx" => "markdown",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" | "zsh" => "bash",
        "css" | "scss" => "css",
        "html" | "htm" => "html",
        "go" => "go",
        // `.h` is C; C++ headers go by `.hpp`, `.hh` and `.hxx`.
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "cmake" => "cmake",
        _ => "text",
    }
}

/// A human name for a language, for a file pane's cursor tooltip.
pub fn language_label(language: &str) -> &'static str {
    match language {
        "rust" => "Rust",
        "typescript" => "TypeScript",
        "tsx" => "TSX",
        "javascript" => "JavaScript",
        "python" => "Python",
        "json" => "JSON",
        "toml" => "TOML",
        "markdown" => "Markdown",
        "yaml" => "YAML",
        "bash" => "Shell",
        "css" => "CSS",
        "html" => "HTML",
        "make" => "Makefile",
        "go" => "Go",
        "c" => "C",
        "cpp" => "C++",
        "cmake" => "CMake",
        _ => "Plain Text",
    }
}

#[cfg(test)]
mod state_tests {
    use super::TerminalState;

    #[test]
    fn a_shell_chosen_from_plus_is_saved_with_its_terminal() {
        let state =
            TerminalState { shell: Some(("Git Bash".into(), "bash.exe".into(), vec!["--login".into()])), ..TerminalState::default() };
        let read: TerminalState = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        assert_eq!(read.shell, state.shell);
        let older: TerminalState = serde_json::from_str(r#"{"cwd": null}"#).unwrap();
        assert_eq!(older.shell, None);
    }
}
