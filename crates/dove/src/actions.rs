//! dove's actions, their key bindings, and the command list the palette shows.

use gpui_kit::assets::IconName;
use gpui_kit::component::dock::{ClosePanel, ToggleZoom};
use gpui_kit::*;
use serde::Deserialize;

use crate::theme::ThemeId;

actions!(
    dove,
    [
        /// The flight sheet on its All tab (commands, then files).
        CommandPalette,
        /// The flight sheet on its Commands tab.
        CommandList,
        /// The flight sheet on its Files tab.
        FileFinder,
        NewTerminal,
        SplitRight,
        SplitDown,
        ToggleExplorer,
        ToggleGitPanel,
        /// The git graph view: history, line staging and the branch stack.
        OpenGitGraph,
        /// The Flow board: issues, branches and pull requests by stage.
        OpenFlowBoard,
        /// The Pull requests block: waiting for your review, yours and
        /// the recently merged, through gh.
        OpenPullRequests,
        /// Back to the code view from the Git, Flow, Profiler or
        /// Orchestration view.
        ShowCodeView,
        ToggleTerminalDock,
        /// Show or hide the dock left of the centre (with nothing in it,
        /// the explorer opens there), and the one to its right (the git
        /// panel).
        ToggleLeftDock,
        ToggleRightDock,
        /// The file that was in front before this one, and back again.
        GoBack,
        GoForward,
        OpenMarkdownPreview,
        OpenFolder,
        ResetLayout,
        SaveFile,
        CloseFile,
        CommitStaged,
        ToggleMarkdownMode,
        /// The settings sheet, on Appearance.
        OpenSettings,
        /// The settings sheet, on MCP servers (an agent's "needs sign-in"
        /// notice).
        OpenMcpSettings,
        /// The settings sheet, on Guards (packs, guard files, stats, the
        /// guard editor).
        OpenGuardsSettings,
        /// The settings sheet, on Toolchains (compilers, build tools and every
        /// language's server).
        OpenToolchainsSettings,
        /// The nest overview of every block.
        NestOverview,
        /// Focus the block of the Nth flight-bar chip.
        FocusBlock1,
        FocusBlock2,
        FocusBlock3,
        FocusBlock4,
        FocusBlock5,
        FocusBlock6,
        FocusBlock7,
        FocusBlock8,
        FocusBlock9,
        /// Start Flock in a new agent block.
        NewAgent,
        /// The project's earlier agent chats, over the focused agent block.
        ShowChatHistory,
        /// The running-agents popover over the dock's agent stack.
        ShowAgents,
        /// The agents manager sheet, on its sessions.
        OpenAgentsManager,
        /// The multi-agent orchestration view of the latest Flock run: the
        /// lead, its workers and what needs you.
        OrchestrationView,
        /// Copy the file pane's absolute path.
        CopyPath,
        /// Copy the file pane's path relative to the project folder.
        CopyRelativePath,
        /// Show the file pane's file selected in the files block.
        RevealInFiles,
        /// Open a terminal in the file pane's folder.
        OpenTerminalHere,
        /// Start Flock on the file pane's selection, with its
        /// path and lines.
        AskAgentAboutSelection,
        /// Build the project with its build system (cargo, CMake, ninja,
        /// make, go, npm scripts).
        BuildProject,
        /// Type-check or lint the project (cargo check, go vet, a lint
        /// script), or build it where there is no such step.
        CheckProject,
        /// Run every test of the folder in the test explorer (which shows
        /// the results).
        TestProject,
        /// Run the tests that failed last time, in the test explorer.
        RerunFailedTests,
        /// The test explorer.
        ShowTests,
        /// Build the selected run target, then run it in a terminal (the
        /// run terminal again when it is still open).
        RunProject,
        /// Stop the build, check or test in progress.
        StopBuild,
        /// Build the selected run target and record a CPU profile of it.
        ProfileProject,
        /// Record a CPU profile of the project's tests.
        ProfileTests,
        /// Record a CPU profile of a running process (or a Go pprof endpoint).
        AttachProfiler,
        /// Open a profile file (samply, pprof, speedscope).
        OpenProfile,
        /// The profiler's panes.
        ShowProfiler,
        /// The assembly of the function at the file pane's cursor, beside
        /// it, with the loop analysis under it.
        ShowDisassembly,
        /// The problems block.
        ShowProblems,
        /// Jump to the next problem (wrapping around).
        NextProblem,
        /// Jump to the previous problem (wrapping around).
        PreviousProblem,
        /// The quick-fix popover for the problem under the file pane's
        /// cursor: the language server's fixes, and asking the agent.
        QuickFix,
        /// The references popover for the symbol at the file pane's cursor
        /// (the language server's `textDocument/references`).
        FindReferences,
        /// Keep the agent's latest changes: dismiss its Changes card.
        KeepChanges,
        /// The first run's welcome, again.
        ShowFirstRun,
        /// Zoom the image of an image file's pane in.
        ZoomImageIn,
        /// Zoom the image of an image file's pane out.
        ZoomImageOut,
        /// Fit the image of an image file's pane to the pane.
        FitImage,
        /// Show the image of an image file's pane at its actual size, one
        /// image pixel per screen pixel.
        ImageActualSize,
        /// The Flock flow editor on the project's flow (Settings › Models
        /// & roles › Flow); the Flock flow, not the Flow board.
        EditFlockFlow,
        // The Flock flow editor's canvas (FLOW_CANVAS_CONTEXT).
        FlowUndo,
        FlowRedo,
        FlowDelete,
        FlowDuplicate,
        FlowCopy,
        FlowCut,
        FlowPaste,
        FlowSelectAll,
        /// Make a swarm of the selected nodes.
        FlowMakeSwarm,
        /// Put a swarm's nodes back in its place.
        FlowUngroup,
        /// Show the selected swarm's inside.
        FlowEnterSwarm,
        /// The palette as a popover at the pointer.
        FlowQuickAdd,
        FlowNudgeLeft,
        FlowNudgeRight,
        FlowNudgeUp,
        FlowNudgeDown,
        FlowNudgeLeftFar,
        FlowNudgeRightFar,
        FlowNudgeUpFar,
        FlowNudgeDownFar,
        /// Fit the flow in the canvas.
        FlowFit,
        FlowZoomIn,
        FlowZoomOut,
        /// Frame the selection.
        FlowFrameSelection,
    ]
);

/// Switch to the theme with this name.
#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = dove, no_json)]
pub struct SelectTheme(pub SharedString);

/// Key context of a file pane.
pub const FILE_CONTEXT: &str = "DoveFile";
/// Key context of the commit message box.
pub const COMMIT_CONTEXT: &str = "DoveCommit";
/// Key context of the diff surface (the Changes pane): single keys work
/// there because a diff is read, not typed into.
pub const CHANGES_CONTEXT: &str = "DoveChanges";
/// Key context of the image view of an image file's pane.
pub const IMAGE_CONTEXT: &str = "DoveImage";
/// Key context of the Flock flow editor's canvas: single keys (Del, Space,
/// F, arrows) work there because nothing on it is typed into.
pub const FLOW_CANVAS_CONTEXT: &str = "DoveFlowCanvas";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(default_bindings());
}

/// dove's own shortcuts, before any preset (see `first_run::keymap`).
pub fn default_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("ctrl-k", CommandPalette, None),
        KeyBinding::new("ctrl-shift-p", CommandList, None),
        KeyBinding::new("ctrl-p", FileFinder, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-tab", NestOverview, None),
        KeyBinding::new("alt-1", FocusBlock1, None),
        KeyBinding::new("alt-2", FocusBlock2, None),
        KeyBinding::new("alt-3", FocusBlock3, None),
        KeyBinding::new("alt-4", FocusBlock4, None),
        KeyBinding::new("alt-5", FocusBlock5, None),
        KeyBinding::new("alt-6", FocusBlock6, None),
        KeyBinding::new("alt-7", FocusBlock7, None),
        KeyBinding::new("alt-8", FocusBlock8, None),
        KeyBinding::new("alt-9", FocusBlock9, None),
        KeyBinding::new("ctrl-shift-a", NewAgent, None),
        KeyBinding::new("alt-a", ShowAgents, None),
        KeyBinding::new("alt-shift-a", OpenAgentsManager, None),
        KeyBinding::new("ctrl-shift-`", NewTerminal, None),
        KeyBinding::new("ctrl-`", ToggleTerminalDock, None),
        KeyBinding::new("ctrl-\\", SplitRight, None),
        KeyBinding::new("ctrl-shift-\\", SplitDown, None),
        KeyBinding::new("ctrl-b", ToggleExplorer, None),
        KeyBinding::new("ctrl-alt--", GoBack, None),
        KeyBinding::new("ctrl-shift--", GoForward, None),
        KeyBinding::new("ctrl-shift-g", ToggleGitPanel, None),
        KeyBinding::new("ctrl-alt-g", OpenGitGraph, None),
        KeyBinding::new("ctrl-o", OpenFolder, None),
        KeyBinding::new("ctrl-shift-j", crate::remote::SwitchHost, None),
        KeyBinding::new("shift-escape", ToggleZoom, None),
        KeyBinding::new("ctrl-s", SaveFile, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-w", CloseFile, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-shift-v", OpenMarkdownPreview, Some(FILE_CONTEXT)),
        KeyBinding::new("alt-shift-c", CopyPath, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-alt-shift-c", CopyRelativePath, Some(FILE_CONTEXT)),
        KeyBinding::new("alt-shift-r", RevealInFiles, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-alt-`", OpenTerminalHere, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-i", AskAgentAboutSelection, Some(FILE_CONTEXT)),
        // Over the editor's own Ctrl+. (its code actions menu): the same
        // depth, bound later, so this one wins.
        KeyBinding::new("ctrl-.", QuickFix, Some("DoveFile > Input")),
        // The editor's go to definition, and the references popover.
        KeyBinding::new("f12", gpui_kit::component::input::GoToDefinition, Some("DoveFile > Input")),
        // Suggestions at the caret (cmd-space is the system's on macOS).
        KeyBinding::new("ctrl-space", gpui_kit::component::input::ShowCompletions, Some("DoveFile > Input")),
        KeyBinding::new("shift-f12", FindReferences, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-=", ZoomImageIn, Some(IMAGE_CONTEXT)),
        KeyBinding::new("ctrl-+", ZoomImageIn, Some(IMAGE_CONTEXT)),
        KeyBinding::new("ctrl--", ZoomImageOut, Some(IMAGE_CONTEXT)),
        KeyBinding::new("ctrl-0", FitImage, Some(IMAGE_CONTEXT)),
        KeyBinding::new("ctrl-z", FlowUndo, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-shift-z", FlowRedo, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-y", FlowRedo, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("delete", FlowDelete, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("backspace", FlowDelete, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-d", FlowDuplicate, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-c", FlowCopy, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-x", FlowCut, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-v", FlowPaste, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-a", FlowSelectAll, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-g", FlowMakeSwarm, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-shift-g", FlowUngroup, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("enter", FlowEnterSwarm, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("space", FlowQuickAdd, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("left", FlowNudgeLeft, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("right", FlowNudgeRight, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("up", FlowNudgeUp, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("down", FlowNudgeDown, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("shift-left", FlowNudgeLeftFar, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("shift-right", FlowNudgeRightFar, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("shift-up", FlowNudgeUpFar, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("shift-down", FlowNudgeDownFar, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-0", FlowFit, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-=", FlowZoomIn, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-+", FlowZoomIn, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl--", FlowZoomOut, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("f", FlowFrameSelection, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("ctrl-enter", CommitStaged, Some(COMMIT_CONTEXT)),
        KeyBinding::new("ctrl-shift-b", BuildProject, None),
        KeyBinding::new("ctrl-alt-b", CheckProject, None),
        KeyBinding::new("ctrl-shift-t", TestProject, None),
        KeyBinding::new("ctrl-alt-t", RerunFailedTests, None),
        // F5 starts debugging (crate::panes::debug); Run without it is Ctrl+F5.
        KeyBinding::new("ctrl-f5", RunProject, None),
        KeyBinding::new("ctrl-shift-m", ShowProblems, None),
        KeyBinding::new("f8", NextProblem, None),
        KeyBinding::new("shift-f8", PreviousProblem, None),
        KeyBinding::new("ctrl-alt-d", ShowDisassembly, None),
        // In the agent block; over its composer's own keys too.
        KeyBinding::new("ctrl-y", KeepChanges, Some(crate::panes::agent::AGENT_CONTEXT)),
        KeyBinding::new("ctrl-y", KeepChanges, Some("DoveAgent > Input")),
    ]
}

/// The key chips for an action's most recent binding, e.g. `["Ctrl", "Shift", "P"]`.
pub fn binding_chips(keymap: &Keymap, action: &dyn Action) -> Vec<SharedString> {
    let Some(binding) = keymap.bindings_for_action(action).next_back() else {
        return Vec::new();
    };
    let mut chips = Vec::new();
    for keystroke in binding.keystrokes() {
        let modifiers = keystroke.modifiers();
        if modifiers.control {
            chips.push("Ctrl".into());
        }
        if modifiers.alt {
            chips.push("Alt".into());
        }
        if modifiers.shift {
            chips.push("Shift".into());
        }
        if modifiers.platform {
            chips.push("Win".into());
        }
        let key = keystroke.key();
        let label = match key {
            "escape" => "Esc".to_string(),
            "enter" => "Enter".to_string(),
            "space" => "Space".to_string(),
            key if key.chars().count() == 1 => key.to_uppercase(),
            key => {
                let mut chars = key.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                    .unwrap_or_default()
            }
        };
        chips.push(label.into());
    }
    chips
}

/// Where a command is listed in the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandGroup {
    Blocks,
    Agents,
    View,
    Git,
    File,
    Build,
}

impl CommandGroup {
    pub fn label(self) -> &'static str {
        match self {
            CommandGroup::Blocks => "Blocks",
            CommandGroup::Agents => "Agents",
            CommandGroup::View => "View",
            CommandGroup::Git => "Git",
            CommandGroup::File => "File",
            CommandGroup::Build => "Build",
        }
    }
}

/// One palette command.
pub struct CommandSpec {
    pub group: CommandGroup,
    pub label: SharedString,
    pub detail: Option<SharedString>,
    pub icon: IconName,
    pub action: Box<dyn Action>,
    /// Why it can't run now (it needs a project and none is open): the
    /// palette lists it disabled with this as its detail.
    pub unavailable: Option<SharedString>,
}

impl Clone for CommandSpec {
    fn clone(&self) -> Self {
        Self {
            group: self.group,
            label: self.label.clone(),
            detail: self.detail.clone(),
            icon: self.icon,
            action: self.action.boxed_clone(),
            unavailable: self.unavailable.clone(),
        }
    }
}

fn spec(
    group: CommandGroup,
    label: &str,
    detail: Option<&str>,
    icon: IconName,
    action: impl Action,
) -> CommandSpec {
    CommandSpec {
        group,
        label: SharedString::from(label.to_string()),
        detail: detail.map(|detail| SharedString::from(detail.to_string())),
        icon,
        action: Box::new(action),
        unavailable: None,
    }
}

/// What a project-scoped command says while no project is open.
pub const NEEDS_PROJECT: &str = "needs a project: open a folder first";

/// Whether `action` works with no project open (the empty window): the
/// palette, opening a project or a window, settings, the
/// welcome and the theme. Everything else works in a project's folder.
pub fn works_without_project(action: &dyn Action) -> bool {
    use std::any::TypeId;
    let id = action.as_any().type_id();
    [
        TypeId::of::<CommandPalette>(),
        TypeId::of::<CommandList>(),
        TypeId::of::<OpenFolder>(),
        TypeId::of::<crate::projects::ProjectSwitcher>(),
        TypeId::of::<crate::projects::NewWindow>(),
        TypeId::of::<OpenSettings>(),
        TypeId::of::<OpenMcpSettings>(),
        TypeId::of::<OpenGuardsSettings>(),
        TypeId::of::<OpenToolchainsSettings>(),
        TypeId::of::<ShowFirstRun>(),
        TypeId::of::<SelectTheme>(),
    ]
    .contains(&id)
}

/// Every command, in palette order. `nest` lists the nest overview, which
/// the user can turn off in settings. Without a `project` open, the
/// commands that need one are marked [`CommandSpec::unavailable`].
pub fn commands(shell: &str, active_theme: ThemeId, nest: bool, project: bool) -> Vec<CommandSpec> {
    use CommandGroup::*;
    let mut commands = vec![
        spec(
            Blocks,
            "New terminal",
            Some(shell),
            IconName::SquareTerminal,
            NewTerminal,
        ),
        spec(
            Blocks,
            "Terminal: split right",
            Some("beside the focused pane"),
            IconName::Columns2,
            SplitRight,
        ),
        spec(
            Blocks,
            "Terminal: split down",
            Some("below the focused pane"),
            IconName::Rows2,
            SplitDown,
        ),
        spec(
            Blocks,
            "Open markdown preview",
            Some("rendered view of the active markdown file"),
            IconName::BookOpen,
            OpenMarkdownPreview,
        ),
        spec(
            Agents,
            "New agent",
            Some("Flock, in a new block"),
            IconName::Sparkles,
            NewAgent,
        ),
        spec(
            Agents,
            "Chat history",
            Some("this project's earlier chats, to reopen"),
            IconName::MessagesSquare,
            ShowChatHistory,
        ),
        spec(
            Agents,
            "Edit Flock flow…",
            Some("design how Flock's agents work together for this project"),
            IconName::Workflow,
            EditFlockFlow,
        ),
    ];
    commands.extend([
        spec(
            Agents,
            "Running agents",
            Some("every session and what it is doing"),
            IconName::Bot,
            ShowAgents,
        ),
        spec(
            Agents,
            "Agents manager",
            Some("every session, its workers and what they cost"),
            IconName::LayoutDashboard,
            OpenAgentsManager,
        ),
        spec(
            Agents,
            "Orchestration view",
            Some("the run's lead, its workers and what needs you"),
            IconName::Workflow,
            OrchestrationView,
        ),
        spec(File, "Open file…", None, IconName::FileSearch, FileFinder),
        spec(File, "Open folder…", Some("as a project of this window"), IconName::FolderOpen, OpenFolder),
        spec(
            File,
            "New window",
            Some("a window of its own, no project open"),
            IconName::AppWindow,
            crate::projects::NewWindow,
        ),
        spec(
            File,
            "Projects…",
            Some("open and recent projects, clone a repository"),
            IconName::FolderKanban,
            crate::projects::ProjectSwitcher,
        ),
        spec(
            View,
            "All projects",
            Some("every open project live: agents, builds, tests"),
            IconName::LayoutDashboard,
            crate::projects::AllProjects,
        ),
        spec(
            File,
            "Close project",
            Some("its blocks; its agents keep running"),
            IconName::FolderX,
            crate::projects::CloseProject,
        ),
        spec(
            File,
            "Switch host…",
            Some("this PC, SSH hosts and WSL, with their sessions"),
            IconName::Server,
            crate::remote::SwitchHost,
        ),
        spec(File, "Save file", None, IconName::Save, SaveFile),
        spec(File, "Close file", None, IconName::X, CloseFile),
        spec(
            View,
            "Settings",
            Some("theme, material, navigation, toolchains"),
            IconName::Settings,
            OpenSettings,
        ),
        spec(
            View,
            "Guards",
            Some("what watches the agents: packs, guard files, stats"),
            IconName::ShieldCheck,
            OpenGuardsSettings,
        ),
        spec(
            View,
            "Toolchains",
            Some("compilers, build tools, language servers: install, update, remove"),
            IconName::Wrench,
            OpenToolchainsSettings,
        ),
        spec(
            View,
            "Show welcome / first run",
            Some("agents, languages, theme, pace and keys"),
            IconName::Sparkles,
            ShowFirstRun,
        ),
    ]);
    if nest {
        commands.push(spec(
            View,
            "Nest overview",
            Some("every block as a card"),
            IconName::LayoutGrid,
            NestOverview,
        ));
    }
    commands.extend([
        spec(View, "Toggle explorer", None, IconName::PanelLeft, ToggleExplorer),
        spec(View, "Toggle git panel", None, IconName::GitBranch, ToggleGitPanel),
        spec(
            View,
            "Git graph & stacks",
            Some("history, line staging, stacked branches"),
            IconName::GitCommitHorizontal,
            OpenGitGraph,
        ),
        spec(
            View,
            "Show code view",
            Some("files, terminals and agents, from the Git, Flow, Profiler or Orchestration view"),
            IconName::FileCode,
            ShowCodeView,
        ),
        spec(
            Git,
            "Flow board",
            Some("issues, TODO.md, branches and PRs by workflow stage"),
            IconName::Workflow,
            OpenFlowBoard,
        ),
        spec(
            Git,
            "Pull requests",
            Some("waiting for your review, yours, recently merged"),
            IconName::GitPullRequest,
            OpenPullRequests,
        ),
        spec(
            View,
            "Toggle terminal dock",
            None,
            IconName::PanelBottom,
            ToggleTerminalDock,
        ),
        spec(View, "Maximize pane", None, IconName::Maximize2, ToggleZoom),
        spec(View, "Close pane", Some("the focused block's shown pane"), IconName::X, ClosePanel),
        spec(
            View,
            "Reset layout",
            Some("restore the default panes"),
            IconName::LayoutDashboard,
            ResetLayout,
        ),
        spec(
            Git,
            "Commit staged changes",
            None,
            IconName::GitCommitHorizontal,
            CommitStaged,
        ),
        spec(
            Git,
            "Open pull request\u{2026}",
            Some("push the branch and open its PR on GitHub"),
            IconName::GitPullRequest,
            crate::github::NewPullRequest,
        ),
        spec(
            Build,
            "Build",
            Some("cargo, CMake, ninja, make, go or npm, as the folder uses"),
            IconName::Hammer,
            BuildProject,
        ),
        spec(
            Build,
            "Check",
            Some("cargo check, go vet or a lint script"),
            IconName::ListChecks,
            CheckProject,
        ),
        spec(
            Build,
            "Test",
            Some("run every test in the test explorer"),
            IconName::FlaskConical,
            TestProject,
        ),
        spec(
            Build,
            "Rerun failed tests",
            Some("the tests that failed last time"),
            IconName::RotateCcw,
            RerunFailedTests,
        ),
        spec(
            Build,
            "Test explorer",
            Some("cargo, go, CTest, pytest, vitest, jest, node and dotnet tests"),
            IconName::FlaskConical,
            ShowTests,
        ),
        spec(
            Build,
            "Run without debugging",
            Some("build the selected target, then run it in a terminal"),
            IconName::Play,
            RunProject,
        ),
        spec(
            Build,
            "Start debugging",
            Some("build what Run runs and debug it, or continue"),
            IconName::Bug,
            crate::panes::debug::StartDebugging,
        ),
        spec(
            Build,
            "Attach to process",
            Some("debug a running program: native, Go, Python, Node or .NET"),
            IconName::Unplug,
            crate::panes::debug::AttachToProcess,
        ),
        spec(Build, "Stop debugging", None, IconName::Square, crate::panes::debug::StopDebugging),
        spec(Build, "Restart debugging", None, IconName::RotateCcw, crate::panes::debug::RestartDebugging),
        spec(Build, "Show debugger", None, IconName::Bug, crate::panes::debug::ShowDebug),
        spec(
            Build,
            "Remove all breakpoints",
            None,
            IconName::Eraser,
            crate::panes::debug::RemoveAllBreakpoints,
        ),
        spec(Build, "Stop build", None, IconName::Square, StopBuild),
        spec(
            Build,
            "Show problems",
            Some("build errors and warnings by file"),
            IconName::CircleAlert,
            ShowProblems,
        ),
        spec(Build, "Next problem", None, IconName::ArrowDown, NextProblem),
        spec(Build, "Previous problem", None, IconName::ArrowUp, PreviousProblem),
        spec(
            Build,
            "Profile",
            Some("build the selected target, then record a CPU profile of it"),
            IconName::Flame,
            ProfileProject,
        ),
        spec(
            Build,
            "Profile tests",
            Some("record a CPU profile of the tests"),
            IconName::Flame,
            ProfileTests,
        ),
        spec(
            Build,
            "Profile: attach to process…",
            Some("a running program, or a Go service's pprof endpoint"),
            IconName::Plug,
            AttachProfiler,
        ),
        spec(
            Build,
            "Profile: open file…",
            Some("samply, pprof or speedscope (py-spy, dotnet-trace)"),
            IconName::FolderOpen,
            OpenProfile,
        ),
        spec(View, "Show profiler", None, IconName::Flame, ShowProfiler),
        spec(
            Build,
            "Show disassembly",
            Some("the function at the cursor: assembly, loops, llvm-mca"),
            IconName::Binary,
            ShowDisassembly,
        ),
    ]);
    for theme in ThemeId::ALL {
        let (icon, description) = match theme {
            ThemeId::Dusk => (IconName::Moon, "warm charcoal"),
            ThemeId::Ivory => (IconName::Sun, "warm light"),
        };
        commands.push(spec(
            View,
            &format!("Theme: {}", theme.name()),
            Some(if theme == active_theme { "current" } else { description }),
            icon,
            SelectTheme(SharedString::new_static(theme.name())),
        ));
    }
    if !project {
        for command in &mut commands {
            if !works_without_project(command.action.as_ref()) {
                command.unavailable = Some(SharedString::new_static(NEEDS_PROJECT));
            }
        }
    }
    commands
}

