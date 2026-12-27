//! dove's actions, their key bindings, and the command list the palette shows.

use gpui_kit::assets::IconName;
use gpui_kit::component::dock::{ClosePanel, ToggleZoom};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::*;
use serde::Deserialize;

use crate::theme::{Appearance, ThemeKey};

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
        /// The Flow board: issues, branches and pull requests by stage.
        OpenFlowBoard,
        /// The Pull requests block: waiting for your review, yours and
        /// the recently merged, through gh.
        OpenPullRequests,
        /// The Code view: files, the editor, terminals and the agents panel.
        ShowCodeView,
        /// The Agents view: every task on a board, by what it needs.
        ShowAgentsView,
        /// The Changes view: your changes and the agents', history,
        /// branches and pull requests.
        ShowChangesView,
        /// The Run view: tasks, tests, the debugger and what runs in the
        /// background.
        ShowRunView,
        /// The branch menu: switch, create, or go to an agent's branch.
        ShowBranches,
        /// The branch menu, asking for a new branch's name.
        NewBranch,
        /// The agents panel's new-task box (Ctrl N).
        NewTask,
        /// The status bar's go to line popup (Ctrl G).
        GoToLine,
        /// The keys for where you are, over the window (Ctrl /).
        ShowKeys,
        /// Keyboard focus to the next area (Files, the editor, the
        /// terminal, the agents panel, the top bar), and back (F6, Shift F6).
        NextArea,
        PreviousArea,
        /// The sidebar's Search tab: find inside the project's files
        /// (Ctrl Shift F).
        FindInFiles,
        /// What needs you, from anywhere (Ctrl Shift N).
        JumpToNeedsYou,
        /// Answer the request in view (the agents panel's task, else the
        /// first that needs you): allow it once (Alt A), deny it (Alt D), or
        /// open its Always allow menu (Alt W).
        AllowRequest,
        DenyRequest,
        AlwaysAllowRequest,
        /// Show or hide the Code view's sidebar (Files, Search, Outline),
        /// its bottom panel, its agents panel, and the status bar.
        ToggleSidebar,
        ToggleBottomPanel,
        ToggleAgentsPanel,
        ToggleStatusBar,
        /// Where the bottom panel sits: below the editor, or right of it.
        BottomPanelBelow,
        BottomPanelRight,
        /// Where the agents panel sits: right or left of the editor, or in
        /// the editor area as a tab.
        AgentsPanelRight,
        AgentsPanelLeft,
        AgentsPanelInEditor,
        /// The agents panel takes the whole Code view, or goes back to its
        /// size.
        MaximizeAgentsPanel,
        /// The bottom panel takes the editor's height, or gives it back.
        MaximizeBottomPanel,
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
        /// Text size one point larger, anywhere (the whole window).
        IncreaseTextSize,
        /// Text size one point smaller.
        DecreaseTextSize,
        /// Text size back to 13.
        ResetTextSize,
        SaveFile,
        /// Save every open file with unsaved changes.
        SaveAll,
        /// The file's unsaved edits go: it is its last saved text again.
        RevertFile,
        /// The file as it is on disk now, over the unsaved edits.
        ReloadFromDisk,
        CloseFile,
        /// Close the window, as its title bar's close button does.
        CloseWindow,
        CommitStaged,
        /// In the Changes page's commit box: commit what is staged, then
        /// push it.
        CommitAndPush,
        ToggleMarkdownMode,
        /// The settings sheet, on Appearance.
        OpenSettings,
        /// In-app Component Preview (Storybook) for Dove's `kit/` design system.
        OpenComponentPreview,
        /// The settings sheet, on MCP servers (an agent's "needs sign-in"
        /// notice).
        OpenMcpSettings,
        /// The settings sheet, on Providers (models and who serves them).
        OpenProvidersSettings,
        /// Settings › Keyboard shortcuts (Ctrl K Ctrl S).
        OpenKeyboardShortcuts,
        /// Import a Zed `keymap.json` into `<config>/dove/keymap.jsonc`.
        ImportZedKeymap,
        /// Open user-global `<config>/dove/tasks.jsonc` (creating the starter template if missing).
        EditTasks,
        /// Open project-local `<project>/.dove/tasks.jsonc` (creating the starter template if missing).
        EditProjectTasks,
        /// Sign `gh` in to GitHub, in a terminal (Settings › Git and GitHub).
        SignInToGitHub,
        /// On the Agents board's selected card: open its task (Enter).
        OpenSelectedTask,
        /// On the Agents board's selected card: allow what it asks
        /// (Ctrl Enter).
        AllowSelectedRequest,
        /// dove's documentation, in the browser.
        OpenDocs,
        /// Check GitHub Releases for a newer Dove version (or open an available
        /// or in-progress update).
        CheckForUpdates,
        /// Open the in-app What's new dialog for the running Dove build.
        WhatsNew,
        /// Tell dove's makers something: a new GitHub issue, in the browser.
        SendFeedback,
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
        /// Import sessions from Pi, Claude Code, Codex, OpenCode, or a backup.
        ImportSessions,
        /// Back up or restore Dove sessions (.jsonl bundle or dove.db snapshot).
        BackupSessions,
        /// The running-agents popover over the dock's agent stack.
        ShowAgents,
        /// The agents manager sheet, on its sessions.
        OpenAgentsManager,
        /// The multi-agent orchestration view of the latest Flock run: the
        /// lead, its workers and what needs you.
        OrchestrationView,
        /// Start a Live Share session on the project's repository: copies
        /// the link teammates join with.
        StartLiveShare,
        /// Join a teammate's Live Share session: paste their link.
        JoinLiveShare,
        /// End the Live Share session you host, or leave the one you joined.
        StopLiveShare,
        /// The Team block: who's in the Live Share session, their work and
        /// agents, predicted conflicts and the health check.
        ShowTeam,
        /// Copy the link of the Live Share session you host.
        CopyLiveShareLink,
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
        /// Go to where the type of the symbol at the file pane's cursor is
        /// defined (the language server's `textDocument/typeDefinition`).
        GoToTypeDefinition,
        /// Go to where the symbol at the file pane's cursor is implemented
        /// (`textDocument/implementation`); several open the references
        /// popover's list.
        GoToImplementation,
        /// The rename popover for the symbol at the file pane's cursor (the
        /// language server's `textDocument/rename`).
        RenameSymbol,
        /// Format the file pane's file with its language server
        /// (`textDocument/formatting`).
        FormatDocument,
        /// The flight sheet on its Symbols tab: the active file's symbols
        /// (`textDocument/documentSymbol`).
        GoToSymbol,
        /// The flight sheet on its Project symbols tab (`workspace/symbol`).
        GoToProjectSymbol,
        /// Keep the agent's latest changes: dismiss its Changes card.
        KeepChanges,
        /// Show who last changed each line of the file pane's file, or hide it.
        ToggleBlame,
        /// Toggle line comments (or block comments for a mid-line selection) in
        /// the active file editor.
        ToggleComments,
        /// Stage the git diff hunk under the cursor (or selected lines).
        StageHunk,
        /// Reset the git diff hunk under the cursor (or selected lines) back to
        /// the git index in the editor buffer, preserving undo history.
        ResetHunk,
        /// Preview the git diff hunk under the cursor inline in the editor.
        PreviewHunk,
        /// Toggle a bookmark on the active editor's current line.
        ToggleBookmark,
        /// Jump to the next project bookmark, wrapping around across files.
        NextBookmark,
        /// Jump to the previous project bookmark, wrapping around across files.
        PreviousBookmark,
        /// Open the Command Palette listing all project bookmarks.
        ListBookmarks,
        /// Move keyboard focus spatially to the nearest visible pane to the left.
        FocusPaneLeft,
        /// Move keyboard focus spatially to the nearest visible pane to the right.
        FocusPaneRight,
        /// Move keyboard focus spatially to the nearest visible pane above.
        FocusPaneUp,
        /// Move keyboard focus spatially to the nearest visible pane below.
        FocusPaneDown,
        /// Activate the next tab in the currently focused pane group.
        NextTab,
        /// Activate the previous tab in the currently focused pane group.
        PreviousTab,
        /// Copy `<relative_path>:<line>` (or `<absolute_path>:<line>` outside
        /// the project) to the clipboard.
        CopyFileLocation,
        /// Select all text in the active file editor.
        SelectAll,
        /// Open and focus the sidebar's Outline tab (or return to the editor
        /// when already focused there).
        ToggleOutline,
        /// Open (if hidden) and focus the sidebar's Files explorer without
        /// closing it when already open.
        FocusExplorer,
        /// Open and focus the active file editor's find bar.
        FindInFile,
        /// Accept the active inline completion suggestion in the focused editor.
        AcceptInlineSuggestion,
        /// Accept the next word of the active inline completion suggestion.
        AcceptInlineSuggestionWord,
        /// The file pane's file's history, over the code.
        ShowFileHistory,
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
        /// Save the flow immediately (or adopt an unsaved flow).
        FlowSave,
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
        /// Tab on the flow canvas: focus the selected node's next pin (above
        /// gpui-component Root's own "tab", which moves focus out of the canvas).
        FlowNextPin,
        FlowPrevPin,
        /// Fit the flow in the canvas.
        FlowFit,
        /// Auto-arrange the flow's nodes without overlaps.
        FlowTidy,
        FlowZoomIn,
        FlowZoomOut,
        /// Frame the selection.
        FlowFrameSelection,
        /// Import a VS Code or Zed theme file (.json / .jsonc) into Dove.
        ImportTheme,
    ]
);

/// Switch to the theme with this name.
#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = dove, no_json)]
pub struct SelectTheme(pub SharedString);

actions!(
    task,
    [
        /// Rerun the last spawned declarative task from `tasks.jsonc`.
        Rerun,
    ]
);

/// Spawn a declarative task by label (`["task::Spawn", { "name": "..." }]` or
/// `["task::Spawn", "..."]`).
#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = task, no_json)]
pub struct Spawn(pub SharedString);

/// Dispatch a parameterized command invocation from `keymap.jsonc`
/// (e.g. `["dove::SelectTheme", "dark"]`, `["vim::SendKeys", ...]`, or
/// `["task::Spawn", { "name": "test" }]`).
#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = dove, no_json)]
pub struct DispatchParameterizedCommand {
    pub id: SharedString,
    pub args_json: Option<SharedString>,
}

impl DispatchParameterizedCommand {
    pub fn from_invocation(inv: &dove_commands::CommandInvocation) -> Self {
        Self {
            id: SharedString::from(inv.id.0.clone()),
            args_json: inv.args.as_ref().and_then(|v| serde_json::to_string(v).ok()).map(SharedString::from),
        }
    }

    pub fn to_invocation(&self) -> dove_commands::CommandInvocation {
        let args = self.args_json.as_deref().and_then(|raw| serde_json::from_str(raw).ok());
        dove_commands::CommandInvocation { id: dove_types::CommandId::new(self.id.as_ref()), args }
    }
}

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
/// Key context of a terminal (`dove_terminal::TerminalView`).
pub const TERMINAL_CONTEXT: &str = "Terminal";
/// Key context of a request's card (`approvals::card`): Alt A, D and W
/// answer it.
pub const REQUEST_CONTEXT: &str = "DoveRequest";
/// Key context of the agents panel: Alt A, D and W answer the request of
/// the task it shows.
pub const AGENTS_PANEL_CONTEXT: &str = "DoveAgentsPanel";
/// Key context of the needs-you list (Ctrl Shift N): Alt A allows the
/// chosen request.
pub const NEEDS_YOU_CONTEXT: &str = "DoveNeedsYou";

/// `secondary!("shift-p")`: the keystroke with the platform's command
/// modifier, Cmd on macOS (`"cmd-shift-p"`) and Ctrl elsewhere
/// (`"ctrl-shift-p"`). [`KeyBinding::new`] takes no `secondary-`.
#[cfg(target_os = "macos")]
macro_rules! secondary {
    ($keys:literal) => {
        concat!("cmd-", $keys)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! secondary {
    ($keys:literal) => {
        concat!("ctrl-", $keys)
    };
}
pub(crate) use secondary;

/// The name of [`secondary!`]'s modifier in hints, "Cmd" on macOS and
/// "Ctrl" elsewhere: `concat!(secondary_name!(), "+S saves it")`.
#[cfg(target_os = "macos")]
macro_rules! secondary_name {
    () => {
        "Cmd"
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! secondary_name {
    () => {
        "Ctrl"
    };
}
pub(crate) use secondary_name;

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(default_bindings());
}

/// dove's own shortcuts, before any preset (see `first_run::keymap`). Cmd
/// on macOS, Ctrl elsewhere ([`secondary!`]), except where macOS takes the
/// Cmd chord for itself: Cmd+Tab and Cmd+` switch apps and windows,
/// Cmd+Space is Spotlight, Cmd+F5 VoiceOver and Cmd+Option+D the Dock.
pub fn default_bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        KeyBinding::new(secondary!("k"), CommandPalette, None),
        KeyBinding::new(secondary!("shift-p"), CommandList, None),
        KeyBinding::new(secondary!("p"), FileFinder, None),
        KeyBinding::new(secondary!(","), OpenSettings, None),
        // Text size anywhere; an image's and the flow canvas's own zoom
        // keys (bound in their contexts) win there.
        KeyBinding::new(secondary!("="), IncreaseTextSize, None),
        KeyBinding::new(secondary!("+"), IncreaseTextSize, None),
        KeyBinding::new(secondary!("shift-="), IncreaseTextSize, None),
        KeyBinding::new(secondary!("-"), DecreaseTextSize, None),
        KeyBinding::new(secondary!("0"), ResetTextSize, None),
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
        KeyBinding::new(secondary!("shift-a"), NewAgent, None),
        // Ctrl / shows the keys for where you are, the editor too (its line
        // comment is Ctrl K Ctrl C).
        KeyBinding::new(secondary!("/"), ShowKeys, None),
        KeyBinding::new("f6", NextArea, None),
        KeyBinding::new("shift-f6", PreviousArea, None),
        KeyBinding::new(secondary!("shift-n"), JumpToNeedsYou, None),
        KeyBinding::new(secondary!("shift-f"), FindInFiles, None),
        // Only where a request shows: elsewhere the keys type (Option on
        // macOS) or reach the shell.
        KeyBinding::new("alt-a", AllowRequest, Some(AGENTS_PANEL_CONTEXT)),
        KeyBinding::new("alt-d", DenyRequest, Some(AGENTS_PANEL_CONTEXT)),
        KeyBinding::new("alt-w", AlwaysAllowRequest, Some(AGENTS_PANEL_CONTEXT)),
        KeyBinding::new("alt-a", AllowRequest, Some(NEEDS_YOU_CONTEXT)),
        KeyBinding::new("alt-a", AllowRequest, Some(REQUEST_CONTEXT)),
        KeyBinding::new("alt-d", DenyRequest, Some(REQUEST_CONTEXT)),
        KeyBinding::new("alt-w", AlwaysAllowRequest, Some(REQUEST_CONTEXT)),
        KeyBinding::new(secondary!("1"), ShowCodeView, None),
        KeyBinding::new(secondary!("2"), ShowAgentsView, None),
        KeyBinding::new(secondary!("3"), ShowChangesView, None),
        KeyBinding::new(secondary!("4"), ShowRunView, None),
        KeyBinding::new("alt-shift-a", OpenAgentsManager, None),
        KeyBinding::new("ctrl-shift-`", NewTerminal, None),
        KeyBinding::new("ctrl-`", ToggleTerminalDock, None),
        KeyBinding::new(secondary!("\\"), SplitRight, None),
        KeyBinding::new(secondary!("shift-\\"), SplitDown, None),
        // Ctrl B shows as the sidebar's key; ToggleExplorer (the same
        // toggle) stays bound after it for the path popover's pin.
        KeyBinding::new(secondary!("b"), ToggleSidebar, None),
        KeyBinding::new(secondary!("b"), ToggleExplorer, None),
        KeyBinding::new(secondary!("j"), ToggleBottomPanel, None),
        KeyBinding::new(secondary!("l"), ToggleAgentsPanel, None),
        KeyBinding::new("ctrl-alt--", GoBack, None),
        KeyBinding::new("ctrl-shift--", GoForward, None),
        KeyBinding::new(secondary!("shift-g"), ToggleGitPanel, None),
        KeyBinding::new(secondary!("alt-g"), ShowChangesView, None),
        KeyBinding::new(secondary!("o"), OpenFolder, None),
        KeyBinding::new(secondary!("shift-j"), MaximizeBottomPanel, None),
        KeyBinding::new("shift-escape", ToggleZoom, None),
        KeyBinding::new(secondary!("s"), SaveFile, Some(FILE_CONTEXT)),
        KeyBinding::new(secondary!("shift-v"), OpenMarkdownPreview, Some(FILE_CONTEXT)),
        KeyBinding::new("alt-shift-c", CopyPath, Some(FILE_CONTEXT)),
        KeyBinding::new(secondary!("alt-shift-c"), CopyRelativePath, Some(FILE_CONTEXT)),
        KeyBinding::new("alt-shift-r", RevealInFiles, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-alt-`", OpenTerminalHere, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-alt-b", ToggleBlame, Some(FILE_CONTEXT)),
        KeyBinding::new(secondary!("i"), AskAgentAboutSelection, Some(FILE_CONTEXT)),
        // Over the editor's own Cmd/Ctrl+. (its code actions menu): the
        // same depth, bound later, so this one wins.
        KeyBinding::new(secondary!("."), QuickFix, Some("DoveFile > Input")),
        // The editor's go to definition, and the references popover.
        KeyBinding::new("f12", gpui_kit::component::input::GoToDefinition, Some("DoveFile > Input")),
        // Suggestions at the caret (cmd-space is the system's on macOS).
        KeyBinding::new("ctrl-space", gpui_kit::component::input::ShowCompletions, Some("DoveFile > Input")),
        KeyBinding::new("shift-f12", FindReferences, Some(FILE_CONTEXT)),
        // As VS Code: rename, format, and the two symbol lists.
        KeyBinding::new("f2", RenameSymbol, Some(FILE_CONTEXT)),
        KeyBinding::new("alt-shift-f", FormatDocument, Some(FILE_CONTEXT)),
        KeyBinding::new(secondary!("shift-o"), GoToSymbol, None),
        KeyBinding::new(secondary!("t"), GoToProjectSymbol, None),
        KeyBinding::new(secondary!("="), ZoomImageIn, Some(IMAGE_CONTEXT)),
        KeyBinding::new(secondary!("+"), ZoomImageIn, Some(IMAGE_CONTEXT)),
        KeyBinding::new(secondary!("-"), ZoomImageOut, Some(IMAGE_CONTEXT)),
        KeyBinding::new(secondary!("0"), FitImage, Some(IMAGE_CONTEXT)),
        KeyBinding::new(secondary!("z"), FlowUndo, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("shift-z"), FlowRedo, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("y"), FlowRedo, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("s"), FlowSave, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("delete", FlowDelete, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("backspace", FlowDelete, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("d"), FlowDuplicate, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("c"), FlowCopy, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("x"), FlowCut, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("v"), FlowPaste, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("a"), FlowSelectAll, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("g"), FlowMakeSwarm, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("shift-g"), FlowUngroup, Some(FLOW_CANVAS_CONTEXT)),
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
        KeyBinding::new("tab", FlowNextPin, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("shift-tab", FlowPrevPin, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("0"), FlowFit, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("="), FlowZoomIn, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("+"), FlowZoomIn, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("-"), FlowZoomOut, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new("f", FlowFrameSelection, Some(FLOW_CANVAS_CONTEXT)),
        KeyBinding::new(secondary!("enter"), CommitStaged, Some(COMMIT_CONTEXT)),
        // In the message too: over the field's own Ctrl+Enter (a line
        // break), which its deeper context would win otherwise.
        KeyBinding::new(secondary!("enter"), CommitStaged, Some("DoveCommit > Input")),
        KeyBinding::new(secondary!("shift-enter"), CommitAndPush, Some(COMMIT_CONTEXT)),
        KeyBinding::new(secondary!("shift-b"), NewBranch, None),
        KeyBinding::new(secondary!("n"), NewTask, None),
        // After NewTask: a binding without a context ties with the innermost
        // context, and the later binding wins the tie.
        KeyBinding::new(secondary!("n"), crate::panes::explorer::NewFile, Some("DoveEmptyEditor")),
        // The Agents board's selected card (`pages::agents`).
        KeyBinding::new("enter", OpenSelectedTask, Some("AgentsPage")),
        KeyBinding::new(secondary!("enter"), AllowSelectedRequest, Some("AgentsPage")),
        KeyBinding::new("ctrl-g", GoToLine, None),
        // Settings ▸ Quit Dove says Ctrl Q (macOS binds Cmd Q itself too).
        KeyBinding::new(secondary!("q"), crate::app_menu::Quit, None),
        KeyBinding::new(secondary!("alt-b"), CheckProject, None),
        KeyBinding::new(secondary!("shift-t"), TestProject, None),
        KeyBinding::new(secondary!("alt-t"), RerunFailedTests, None),
        // F5 starts debugging (crate::panes::debug); Run without it is Ctrl+F5.
        KeyBinding::new("ctrl-f5", RunProject, None),
        KeyBinding::new(secondary!("shift-m"), ShowProblems, None),
        KeyBinding::new("f8", NextProblem, None),
        KeyBinding::new("shift-f8", PreviousProblem, None),
        KeyBinding::new("ctrl-alt-d", ShowDisassembly, None),
        // The focused block, whatever it is: each pane group takes Close for
        // its shown pane (a file asks to save first). With nothing left to
        // close, the window closes on macOS (`ProjectShell`).
        KeyBinding::new(secondary!("w"), ClosePanel, None),
        // The shell's own control keys stay the shell's in a terminal:
        // Ctrl+L clears, Ctrl+G cancels, Ctrl+N is the next command, Ctrl+J
        // a newline, Ctrl+Q resumes output and Ctrl+/ undoes (readline).
        KeyBinding::new("ctrl-l", NoAction, Some(TERMINAL_CONTEXT)),
        KeyBinding::new("ctrl-g", NoAction, Some(TERMINAL_CONTEXT)),
        KeyBinding::new("ctrl-n", NoAction, Some(TERMINAL_CONTEXT)),
        KeyBinding::new("ctrl-j", NoAction, Some(TERMINAL_CONTEXT)),
        KeyBinding::new("ctrl-q", NoAction, Some(TERMINAL_CONTEXT)),
        KeyBinding::new("ctrl-/", NoAction, Some(TERMINAL_CONTEXT)),
    ];
    if cfg!(target_os = "macos") {
        bindings.push(KeyBinding::new("cmd-shift-w", CloseWindow, None));
    } else {
        bindings.extend([
            KeyBinding::new("ctrl-shift-w", CloseWindow, None),
            KeyBinding::new("alt-f4", CloseWindow, None),
            // Ctrl+W in a terminal is the shell's (delete the word before
            // the cursor); Ctrl+Shift+W closes it there, as in VS Code.
            KeyBinding::new("ctrl-w", NoAction, Some(TERMINAL_CONTEXT)),
            KeyBinding::new("ctrl-shift-w", ClosePanel, Some(TERMINAL_CONTEXT)),
            // Ctrl+T is the shell's too (swap two characters, fzf's files).
            KeyBinding::new("ctrl-t", NoAction, Some(TERMINAL_CONTEXT)),
        ]);
    }
    bindings
}

/// The key chips for an action's most recent binding, in the platform's
/// names and order: `["Ctrl", "Shift", "P"]`, or `["⇧", "⌘", "P"]` on macOS.
/// A binding that holds everywhere wins over one only a pane's context has
/// (Close is Ctrl W, not the terminal's Ctrl Shift W).
pub fn binding_chips(keymap: &Keymap, action: &dyn Action) -> Vec<SharedString> {
    let everywhere = keymap.bindings_for_action(action).rfind(|binding| binding.predicate().is_none());
    let Some(binding) = everywhere.or_else(|| keymap.bindings_for_action(action).next_back()) else {
        return Vec::new();
    };
    binding.keystrokes().iter().flat_map(|keystroke| Kbd::parts(keystroke.as_keystroke())).collect()
}

/// The key chips of `action`'s latest binding that holds with the focus
/// under `contexts` (outermost first): the editor's Copy, not the
/// terminal's.
pub fn binding_chips_in(keymap: &Keymap, action: &dyn Action, contexts: &[&str]) -> Vec<SharedString> {
    let stack: Vec<KeyContext> = contexts.iter().filter_map(|context| KeyContext::parse(context).ok()).collect();
    // As the keymap matches: a context at any depth of the stack.
    let holds =
        |binding: &&KeyBinding| binding.predicate().is_none_or(|predicate| (1..=stack.len()).any(|depth| predicate.eval(&stack[..depth])));
    let Some(binding) = keymap.bindings_for_action(action).rfind(holds) else {
        return Vec::new();
    };
    binding.keystrokes().iter().flat_map(|keystroke| Kbd::parts(keystroke.as_keystroke())).collect()
}

/// `keys` ("cmd-enter", "ctrl-k ctrl-s") in the platform's names, as the
/// chips print them: "⌘ ⏎" on macOS, "Ctrl Enter" elsewhere.
pub fn keys_name(keys: &str) -> SharedString {
    let os = if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else if cfg!(windows) {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    };
    let strokes = keys.split(' ').filter_map(|stroke| Keystroke::parse_with_os(stroke, os).ok());
    strokes.flat_map(|stroke| Kbd::parts(&stroke)).collect::<Vec<_>>().join(" ").into()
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
            CommandGroup::Blocks => "Panes",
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
    /// Extra words the palette finds it by, not shown.
    pub words: &'static str,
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
            words: self.words,
            unavailable: self.unavailable.clone(),
        }
    }
}

impl CommandSpec {
    /// Extra words the palette finds the command by.
    fn words(mut self, words: &'static str) -> Self {
        self.words = words;
        self
    }

    /// Whether a word of `query` (lowercase) starts one of the command's
    /// extra words. Fewer than four letters may start anything ("col").
    pub fn known_as(&self, query: &str) -> bool {
        query
            .split_whitespace()
            .filter(|typed| typed.chars().count() >= 4)
            .any(|typed| self.words.split_whitespace().any(|word| word.starts_with(typed)))
    }
}

/// What people call working through Live Share, for Start and Join.
const LIVE_SHARE_WORDS: &str = "teammates collaborate collaboration collaborator pair pairing programming together multiplayer";

fn spec(group: CommandGroup, label: &str, detail: Option<&str>, icon: IconName, action: impl Action) -> CommandSpec {
    CommandSpec {
        group,
        label: SharedString::from(label.to_string()),
        detail: detail.map(|detail| SharedString::from(detail.to_string())),
        icon,
        action: Box::new(action),
        words: "",
        unavailable: None,
    }
}

/// What a project-scoped command says while no project is open.
pub const NEEDS_PROJECT: &str = "needs a project: open a folder first";

/// What Run tests says in a project no test runner serves.
pub const NO_TESTS: &str = "no tests here: no test runner found in this project";

/// Mark the commands that run tests [`CommandSpec::unavailable`]: the
/// project has none (an empty folder, a README).
pub fn no_tests(commands: &mut [CommandSpec]) {
    use std::any::TypeId;
    for command in commands {
        let id = command.action.as_any().type_id();
        if command.unavailable.is_none() && (id == TypeId::of::<TestProject>() || id == TypeId::of::<RerunFailedTests>()) {
            command.unavailable = Some(SharedString::new_static(NO_TESTS));
        }
    }
}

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
        TypeId::of::<CloseWindow>(),
        TypeId::of::<OpenSettings>(),
        TypeId::of::<OpenComponentPreview>(),
        TypeId::of::<OpenMcpSettings>(),
        TypeId::of::<OpenProvidersSettings>(),
        TypeId::of::<OpenKeyboardShortcuts>(),
        TypeId::of::<ImportZedKeymap>(),
        TypeId::of::<EditTasks>(),
        TypeId::of::<Spawn>(),
        TypeId::of::<Rerun>(),
        TypeId::of::<SignInToGitHub>(),
        TypeId::of::<OpenDocs>(),
        TypeId::of::<CheckForUpdates>(),
        TypeId::of::<WhatsNew>(),
        TypeId::of::<SendFeedback>(),
        TypeId::of::<OpenGuardsSettings>(),
        TypeId::of::<OpenToolchainsSettings>(),
        TypeId::of::<StopLiveShare>(),
        TypeId::of::<CopyLiveShareLink>(),
        TypeId::of::<ShowFirstRun>(),
        TypeId::of::<SelectTheme>(),
        TypeId::of::<ImportTheme>(),
    ]
    .contains(&id)
}

/// Every command, in palette order. `nest` lists the nest overview, which
/// the user can turn off in settings. Without a `project` open, the
/// commands that need one are marked [`CommandSpec::unavailable`].
pub fn commands(shell: &str, active_theme: &ThemeKey, nest: bool, project: bool) -> Vec<CommandSpec> {
    use CommandGroup::*;
    let mut commands = vec![
        spec(Blocks, "New terminal", Some(shell), IconName::SquareTerminal, NewTerminal),
        spec(Blocks, "Terminal: split right", Some("beside the focused pane"), IconName::Columns2, SplitRight),
        spec(Blocks, "Terminal: split down", Some("below the focused pane"), IconName::Rows2, SplitDown),
        spec(Blocks, "Open markdown preview", Some("rendered view of the active markdown file"), IconName::BookOpen, OpenMarkdownPreview),
        spec(Agents, "New task", None, IconName::Plus, NewTask),
        spec(Agents, "New agent", Some("Flock, in a new block"), IconName::Sparkles, NewAgent),
        spec(Agents, "Chat history", Some("this project's earlier chats, to reopen"), IconName::MessagesSquare, ShowChatHistory),
        spec(
            Agents,
            "Import sessions…",
            Some("bring chats from Pi, Claude Code, Codex, OpenCode, or another folder"),
            IconName::ArrowDown,
            ImportSessions,
        ),
        spec(
            Agents,
            "Back up or restore sessions…",
            Some("export Dove chats as a portable backup or restore from one"),
            IconName::Save,
            BackupSessions,
        ),
        spec(
            Agents,
            "Edit Flock flow…",
            Some("design how Flock's agents work together for this project"),
            IconName::Workflow,
            EditFlockFlow,
        ),
        spec(Agents, "Keep the agent's change here", Some("the change at the cursor"), IconName::Check, KeepChanges),
    ];
    commands.extend([
        spec(Agents, "Running agents", Some("every session and what it is doing"), IconName::Bot, ShowAgents),
        spec(Agents, "Agents manager", Some("every session, its workers and what they cost"), IconName::LayoutDashboard, OpenAgentsManager),
        spec(Agents, "Orchestration view", Some("the run's lead, its workers and what needs you"), IconName::Workflow, OrchestrationView),
        spec(
            Agents,
            "Start Live Share",
            Some("work with a teammate on this repository: their agents and yours coordinate"),
            IconName::Users,
            StartLiveShare,
        )
        .words(LIVE_SHARE_WORDS),
        spec(
            Agents,
            "Join Live Share…",
            Some("work with a teammate: open the same repository, then paste their link"),
            IconName::Link,
            JoinLiveShare,
        )
        .words(LIVE_SHARE_WORDS),
        spec(Agents, "Team", Some("who's in the Live Share session, their work and predicted conflicts"), IconName::Users, ShowTeam),
        spec(Agents, "Copy Live Share link", None, IconName::Copy, CopyLiveShareLink),
        spec(Agents, "Stop Live Share", Some("end the session you host, or leave"), IconName::LogOut, StopLiveShare),
        spec(
            Agents,
            "Show the agents' browser",
            Some("bring back the live browser windows you closed"),
            IconName::Globe,
            crate::browser_live::ShowBrowser,
        ),
        spec(File, "Open file…", None, IconName::FileSearch, FileFinder),
        spec(File, "Open folder…", Some("as a project of this window"), IconName::FolderOpen, OpenFolder),
        spec(File, "New window", Some("a window of its own, no project open"), IconName::AppWindow, crate::projects::NewWindow),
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
        spec(File, "Close project", Some("its blocks; its agents keep running"), IconName::FolderX, crate::projects::CloseProject),
        spec(File, "Switch host…", Some("this PC, SSH hosts and WSL, with their sessions"), IconName::Server, crate::remote::SwitchHost),
        spec(File, "Save file", None, IconName::Save, SaveFile),
        spec(File, "Save all", Some("every open file with unsaved changes"), IconName::Save, SaveAll),
        spec(File, "Revert file", Some("drop the unsaved changes; Undo brings them back"), IconName::Undo2, RevertFile),
        spec(File, "Reload from disk", Some("the file as it is on disk now"), IconName::RefreshCw, ReloadFromDisk),
        spec(File, "Close file", None, IconName::X, CloseFile),
        spec(
            File,
            "Go to symbol in file…",
            Some("the active file's functions and types, from its language server"),
            IconName::Braces,
            GoToSymbol,
        ),
        spec(
            File,
            "Go to symbol in project…",
            Some("any function or type by name, from the language servers"),
            IconName::Braces,
            GoToProjectSymbol,
        ),
        spec(File, "Go to type definition", Some("of the symbol at the cursor"), IconName::Shapes, GoToTypeDefinition),
        spec(File, "Go to implementation", Some("of the symbol at the cursor"), IconName::Shapes, GoToImplementation),
        spec(File, "Rename symbol", Some("everywhere it is used"), IconName::PencilLine, RenameSymbol),
        spec(File, "Format document", Some("with the file's language server"), IconName::WandSparkles, FormatDocument),
        spec(
            File,
            "Toggle comments",
            Some("line comments, or block comments for a mid-line selection"),
            IconName::MessageSquare,
            ToggleComments,
        ),
        spec(File, "Select all", Some("all text in the active editor"), IconName::FileCode, SelectAll),
        spec(File, "Find in file", Some("search inside the active editor"), IconName::Search, FindInFile),
        spec(File, "Copy file location", Some("relative path and line number (path:line)"), IconName::Copy, CopyFileLocation),
        spec(File, "Accept inline suggestion", Some("insert the active inline completion"), IconName::Sparkles, AcceptInlineSuggestion),
        spec(
            File,
            "Accept inline suggestion word",
            Some("insert the next word of the active inline completion"),
            IconName::Sparkles,
            AcceptInlineSuggestionWord,
        ),
        spec(File, "Toggle bookmark", Some("mark or unmark the current line"), IconName::Bookmark, ToggleBookmark),
        spec(File, "Next bookmark", Some("jump to the next bookmark across the project"), IconName::ArrowDown, NextBookmark),
        spec(File, "Previous bookmark", Some("jump to the previous bookmark across the project"), IconName::ArrowUp, PreviousBookmark),
        spec(File, "List bookmarks…", Some("browse and jump to every bookmark in this project"), IconName::Bookmark, ListBookmarks),
        spec(View, "Settings", Some("theme, material, navigation, toolchains"), IconName::Settings, OpenSettings),
        spec(
            View,
            "Developer: Component Preview",
            Some("inspect UI kit controls, themes, elevation, and density live"),
            IconName::Shapes,
            OpenComponentPreview,
        ),
        spec(View, "Guards", Some("what watches the agents: packs, guard files, stats"), IconName::ShieldCheck, OpenGuardsSettings),
        spec(
            View,
            "Toolchains",
            Some("compilers, build tools, language servers: install, update, remove"),
            IconName::Wrench,
            OpenToolchainsSettings,
        ),
        spec(View, "Show welcome / first run", Some("agents, languages, theme, pace and keys"), IconName::Sparkles, ShowFirstRun),
        spec(
            View,
            "Check for updates",
            Some("check for a newer Dove release or install an available update"),
            IconName::CircleArrowUp,
            CheckForUpdates,
        ),
        spec(View, "What's new in Dove", Some("release notes and build details for this version"), IconName::Sparkles, WhatsNew),
    ]);
    if nest {
        commands.push(spec(View, "All panes", Some("every open pane as a card"), IconName::LayoutGrid, NestOverview));
    }
    commands.extend([
        spec(View, "Toggle explorer", None, IconName::PanelLeft, ToggleExplorer),
        spec(View, "Focus explorer", Some("open and focus the Files sidebar"), IconName::FolderOpen, FocusExplorer),
        spec(View, "Toggle outline", Some("open and focus the sidebar's Outline tab"), IconName::ListChecks, ToggleOutline),
        spec(View, "Toggle left dock", Some("show or hide the left dock"), IconName::PanelLeft, ToggleLeftDock),
        spec(View, "Toggle right dock", Some("show or hide the right dock"), IconName::PanelRight, ToggleRightDock),
        spec(View, "Import Zed keymap\u{2026}", Some("merge a Zed keymap.json into keymap.jsonc"), IconName::Keyboard, ImportZedKeymap),
        spec(Build, "Edit tasks.jsonc", Some("user-global declarative tasks"), IconName::SquareTerminal, EditTasks),
        spec(
            Build,
            "Edit project tasks (.dove/tasks.jsonc)",
            Some("project-local declarative tasks"),
            IconName::SquareTerminal,
            EditProjectTasks,
        ),
        spec(Build, "Task: rerun last task", Some("rerun the last declarative task"), IconName::RotateCcw, Rerun),
        spec(Blocks, "Focus pane left", Some("move focus to the nearest pane to the left"), IconName::ArrowLeft, FocusPaneLeft),
        spec(Blocks, "Focus pane right", Some("move focus to the nearest pane to the right"), IconName::ArrowRight, FocusPaneRight),
        spec(Blocks, "Focus pane up", Some("move focus to the nearest pane above"), IconName::ArrowUp, FocusPaneUp),
        spec(Blocks, "Focus pane down", Some("move focus to the nearest pane below"), IconName::ArrowDown, FocusPaneDown),
        spec(Blocks, "Next tab", Some("switch to the next tab in the focused pane"), IconName::ChevronRight, NextTab),
        spec(Blocks, "Previous tab", Some("switch to the previous tab in the focused pane"), IconName::ChevronLeft, PreviousTab),
        spec(View, "Find in files", Some("search inside the project's files"), IconName::Search, FindInFiles),
        spec(View, "Toggle git panel", None, IconName::GitBranch, ToggleGitPanel),
        spec(
            View,
            "Show changes view",
            Some("your changes, the agents', history, branches and pull requests"),
            IconName::GitCompare,
            ShowChangesView,
        ),
        spec(
            View,
            "Show code view",
            Some("files, terminals and agents, from the Git, Flow, Profiler or Orchestration view"),
            IconName::FileCode,
            ShowCodeView,
        ),
        spec(Git, "Flow board", Some("issues, TODO.md, branches and PRs by workflow stage"), IconName::Workflow, OpenFlowBoard),
        spec(Git, "Switch branch…", Some("the branch menu: switch, stash and switch, agents' branches"), IconName::GitBranch, ShowBranches),
        spec(Git, "New branch…", Some("from here, taking your changes along"), IconName::GitBranch, NewBranch),
        spec(Git, "Blame", Some("who last changed each line of this file"), IconName::RotateCcwClock, ToggleBlame),
        spec(Git, "Stage hunk", Some("stage the git change at the cursor or selection"), IconName::Check, StageHunk),
        spec(Git, "Reset hunk", Some("revert the git change at the cursor or selection in the buffer"), IconName::RotateCcw, ResetHunk),
        spec(Git, "Preview hunk", Some("show or hide the git diff hunk inline at the cursor"), IconName::Eye, PreviewHunk),
        spec(Git, "File history", Some("every commit that changed this file"), IconName::RotateCcwClock, ShowFileHistory),
        spec(Git, "Pull requests", Some("waiting for your review, yours, recently merged"), IconName::GitPullRequest, OpenPullRequests),
        spec(View, "Toggle terminal dock", None, IconName::PanelBottom, ToggleTerminalDock),
        spec(View, "Maximize pane", None, IconName::Maximize2, ToggleZoom),
        spec(View, "Close pane", Some("the focused block's shown pane"), IconName::X, ClosePanel),
        spec(View, "Close window", None, IconName::X, CloseWindow),
        spec(View, "Reset layout", Some("restore the default panes"), IconName::LayoutDashboard, ResetLayout),
        spec(View, "Larger text", Some("the whole window"), IconName::AArrowUp, IncreaseTextSize),
        spec(View, "Smaller text", Some("the whole window"), IconName::AArrowDown, DecreaseTextSize),
        spec(View, "Reset text size", None, IconName::Type, ResetTextSize),
        spec(Git, "Commit staged changes", None, IconName::GitCommitHorizontal, CommitStaged),
        spec(
            Git,
            "Open pull request\u{2026}",
            Some("push the branch and open its PR on GitHub"),
            IconName::GitPullRequest,
            crate::github::NewPullRequest,
        ),
        spec(Build, "Build", Some("cargo, CMake, ninja, make, go or npm, as the folder uses"), IconName::Hammer, BuildProject),
        spec(Build, "Check", Some("cargo check, go vet or a lint script"), IconName::ListChecks, CheckProject),
        spec(Build, "Run tests", Some("every test, in the test explorer"), IconName::Play, TestProject),
        spec(Build, "Rerun failed tests", Some("the tests that failed last time"), IconName::RotateCcw, RerunFailedTests),
        spec(
            Build,
            "Test explorer",
            Some("cargo, go, CTest, pytest, vitest, jest, node and dotnet tests"),
            IconName::FlaskConical,
            ShowTests,
        ),
        spec(Build, "Run without debugging", Some("build the selected target, then run it in a terminal"), IconName::Play, RunProject),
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
        spec(Build, "Remove all breakpoints", None, IconName::Eraser, crate::panes::debug::RemoveAllBreakpoints),
        spec(Build, "Stop build", None, IconName::Square, StopBuild),
        spec(Build, "Show problems", Some("build errors and warnings by file"), IconName::CircleAlert, ShowProblems),
        spec(Build, "Next problem", None, IconName::ArrowDown, NextProblem),
        spec(Build, "Previous problem", None, IconName::ArrowUp, PreviousProblem),
        spec(Build, "Profile", Some("build the selected target, then record a CPU profile of it"), IconName::Flame, ProfileProject),
        spec(Build, "Profile tests", Some("record a CPU profile of the tests"), IconName::Flame, ProfileTests),
        spec(
            Build,
            "Profile: attach to process…",
            Some("a running program, or a Go service's pprof endpoint"),
            IconName::Plug,
            AttachProfiler,
        ),
        spec(Build, "Profile: open file…", Some("samply, pprof or speedscope (py-spy, dotnet-trace)"), IconName::FolderOpen, OpenProfile),
        spec(View, "Show profiler", None, IconName::Flame, ShowProfiler),
        spec(Build, "Show disassembly", Some("the function at the cursor: assembly, loops, llvm-mca"), IconName::Binary, ShowDisassembly),
    ]);
    let reg = crate::theme::registry_snapshot();
    for theme in reg.list() {
        let icon = match theme.key.appearance {
            Appearance::Dark => IconName::Moon,
            Appearance::Light => IconName::Sun,
        };
        let detail = if theme.key.id == active_theme.id {
            "current".to_owned()
        } else if let Some(desc) = &theme.description {
            desc.clone()
        } else {
            format!("{} theme", theme.key.appearance.as_str())
        };
        commands.push(spec(
            View,
            &format!("Theme: {}", theme.name),
            Some(&detail),
            icon,
            SelectTheme(SharedString::from(theme.key.id.clone())),
        ));
    }
    commands.push(spec(
        View,
        "Theme: Import VS Code or Zed theme…",
        Some("convert a .json or .jsonc color theme into Dove"),
        IconName::Download,
        ImportTheme,
    ));
    if !project {
        for command in &mut commands {
            if !works_without_project(command.action.as_ref()) {
                command.unavailable = Some(SharedString::new_static(NEEDS_PROJECT));
            }
        }
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    /// The action `keys` runs with focus under `contexts` (outermost first).
    fn action_for(keys: &'static str, contexts: &[&str]) -> Option<&'static str> {
        let keymap = Keymap::new(default_bindings());
        let stack: Vec<KeyContext> = contexts.iter().map(|context| KeyContext::parse(context).unwrap()).collect();
        let (bindings, _) = keymap.bindings_for_input(&[Keystroke::parse(keys).unwrap()], &stack);
        bindings.first().map(|binding| binding.action().name())
    }

    #[test]
    fn close_takes_the_focused_block_and_leaves_the_shell_its_ctrl_w() {
        let files = ["Root", "DoveWorkspace", "DoveExplorer"];
        let file = ["Root", "DoveWorkspace", FILE_CONTEXT];
        let terminal = ["Root", "DoveWorkspace", TERMINAL_CONTEXT];
        assert_eq!(action_for(secondary!("w"), &files), Some("dock::ClosePanel"));
        assert_eq!(action_for(secondary!("w"), &file), Some("dock::ClosePanel"));
        // Ctrl+W is the shell's delete-previous-word everywhere.
        assert_eq!(action_for("ctrl-w", &terminal), None);
        if cfg!(target_os = "macos") {
            assert_eq!(action_for("cmd-w", &terminal), Some("dock::ClosePanel"));
            assert_eq!(action_for("cmd-shift-w", &terminal), Some("dove::CloseWindow"));
        } else {
            assert_eq!(action_for("ctrl-shift-w", &terminal), Some("dock::ClosePanel"));
            assert_eq!(action_for("ctrl-shift-w", &files), Some("dove::CloseWindow"));
            assert_eq!(action_for("alt-f4", &terminal), Some("dove::CloseWindow"));
        }
    }

    #[test]
    fn editor_keys_reach_the_file_pane_and_leave_the_others_theirs() {
        let files = ["Root", "DoveWorkspace", "DoveExplorer"];
        let file = ["Root", "DoveWorkspace", FILE_CONTEXT];
        let editor = ["Root", "DoveWorkspace", FILE_CONTEXT, "Input"];
        let terminal = ["Root", "DoveWorkspace", TERMINAL_CONTEXT];
        assert_eq!(action_for("f2", &editor), Some("dove::RenameSymbol"));
        assert_eq!(action_for("alt-shift-f", &editor), Some("dove::FormatDocument"));
        // F2 renames the selected file in the files block (its own binding).
        assert_eq!(action_for("f2", &files), None);
        assert_eq!(action_for("alt-shift-f", &terminal), None);
        // The symbol lists open from anywhere.
        for contexts in [&files[..], &file[..], &editor[..]] {
            assert_eq!(action_for(secondary!("shift-o"), contexts), Some("dove::GoToSymbol"));
            assert_eq!(action_for(secondary!("t"), contexts), Some("dove::GoToProjectSymbol"));
        }
        // Ctrl+T stays the shell's; Cmd+T on macOS is free there.
        assert_eq!(action_for("ctrl-t", &terminal), None);
        // Existing keys keep their actions.
        assert_eq!(action_for(secondary!("o"), &editor), Some("dove::OpenFolder"));
        assert_eq!(action_for(secondary!("shift-t"), &editor), Some("dove::TestProject"));
        assert_eq!(action_for("shift-f12", &editor), Some("dove::FindReferences"));
    }

    #[test]
    fn ctrl_n_makes_a_file_in_the_empty_editor_and_a_task_elsewhere() {
        let empty = ["Root", "DoveWorkspace", "DoveEmptyEditor"];
        let file = ["Root", "DoveWorkspace", FILE_CONTEXT];
        assert_eq!(action_for(secondary!("n"), &empty), Some(crate::panes::explorer::NewFile.name()));
        assert_eq!(action_for(secondary!("n"), &file), Some(NewTask.name()));
    }

    #[test]
    fn text_size_keys_work_anywhere_but_an_image_keeps_its_zoom() {
        let file = ["Root", "DoveWorkspace", FILE_CONTEXT];
        let terminal = ["Root", "DoveWorkspace", TERMINAL_CONTEXT];
        let image = ["Root", "DoveWorkspace", IMAGE_CONTEXT];
        assert_eq!(action_for(secondary!("="), &file), Some(IncreaseTextSize.name()));
        assert_eq!(action_for(secondary!("-"), &terminal), Some(DecreaseTextSize.name()));
        assert_eq!(action_for(secondary!("0"), &file), Some(ResetTextSize.name()));
        assert_eq!(action_for(secondary!("="), &image), Some(ZoomImageIn.name()));
        assert_eq!(action_for(secondary!("0"), &image), Some(FitImage.name()));
    }

    #[test]
    fn the_shells_control_keys_reach_a_terminal() {
        let terminal = ["Root", "DoveWorkspace", TERMINAL_CONTEXT];
        let file = ["Root", "DoveWorkspace", FILE_CONTEXT];
        for keys in ["ctrl-l", "ctrl-g", "ctrl-n", "ctrl-j", "ctrl-q", "ctrl-/"] {
            assert_eq!(action_for(keys, &terminal), None, "{keys} is the shell's");
        }
        // Elsewhere they keep their actions.
        assert_eq!(action_for("ctrl-g", &file), Some(GoToLine.name()));
        assert_eq!(action_for(secondary!("l"), &file), Some(ToggleAgentsPanel.name()));
        // Add to chat in a terminal is off Ctrl L.
        let mut bindings = default_bindings();
        bindings.extend(crate::panes::terminal::key_bindings());
        let keymap = Keymap::new(bindings);
        let stack: Vec<KeyContext> = terminal.iter().map(|context| KeyContext::parse(context).unwrap()).collect();
        let action =
            |keys| keymap.bindings_for_input(&[Keystroke::parse(keys).unwrap()], &stack).0.first().map(|binding| binding.action().name());
        assert_eq!(action("ctrl-l"), None);
        assert_eq!(action(secondary!("shift-l")), Some(crate::panes::terminal::AddToChat.name()));
    }

    #[test]
    fn request_keys_answer_only_where_a_request_shows() {
        let editor = ["Root", "DoveWorkspace", FILE_CONTEXT, "Input"];
        let terminal = ["Root", "DoveWorkspace", TERMINAL_CONTEXT];
        let panel = ["Root", "DoveWorkspace", AGENTS_PANEL_CONTEXT, "Input"];
        let card = ["Root", "DoveWorkspace", "AgentsPage", REQUEST_CONTEXT];
        let needs_you = ["Root", "DoveWorkspace", NEEDS_YOU_CONTEXT];
        for keys in ["alt-a", "alt-d", "alt-w"] {
            assert_eq!(action_for(keys, &editor), None, "{keys} types in the editor");
            assert_eq!(action_for(keys, &terminal), None, "{keys} reaches the shell");
        }
        assert_eq!(action_for("alt-a", &panel), Some(AllowRequest.name()));
        assert_eq!(action_for("alt-d", &panel), Some(DenyRequest.name()));
        assert_eq!(action_for("alt-w", &card), Some(AlwaysAllowRequest.name()));
        assert_eq!(action_for("alt-a", &needs_you), Some(AllowRequest.name()));
        assert_eq!(action_for("alt-d", &needs_you), None);
    }

    #[test]
    fn ctrl_enter_in_the_commit_message_commits_instead_of_breaking_the_line() {
        use gpui_kit::component::input::Enter;
        // The message field's own Enter keys, as gpui-component binds them
        // (before dove's).
        let mut bindings = vec![
            KeyBinding::new("enter", Enter { secondary: false, shift: false }, Some("Input")),
            KeyBinding::new("shift-enter", Enter { secondary: false, shift: true }, Some("Input")),
            KeyBinding::new(secondary!("enter"), Enter { secondary: true, shift: false }, Some("Input")),
        ];
        bindings.extend(default_bindings());
        let keymap = Keymap::new(bindings);
        let action = |keys, contexts: &[&str]| {
            let stack: Vec<KeyContext> = contexts.iter().map(|context| KeyContext::parse(context).unwrap()).collect();
            keymap.bindings_for_input(&[Keystroke::parse(keys).unwrap()], &stack).0.first().map(|binding| binding.action().name())
        };
        let message = ["Root", "DoveWorkspace", COMMIT_CONTEXT, "Input"];
        assert_eq!(action(secondary!("enter"), &message), Some(CommitStaged.name()));
        assert_eq!(action(secondary!("shift-enter"), &message), Some(CommitAndPush.name()));
        // Enter and Shift+Enter still break the message's lines.
        let line_break = Enter { secondary: false, shift: false }.name();
        assert_eq!(action("enter", &message), Some(line_break));
        assert_eq!(action("shift-enter", &message), Some(line_break));
        // Outside the commit box the field keeps its Ctrl+Enter (the chat
        // box steers with it).
        let composer = ["Root", "DoveWorkspace", "DoveComposer", "Input"];
        assert_eq!(action(secondary!("enter"), &composer), Some(line_break));
        assert_eq!(action(secondary!("shift-enter"), &composer), None);
    }

    #[test]
    fn hints_name_the_key_bound_where_the_focus_is() {
        use gpui_kit::component::input;
        // The editor's Copy and the terminal's are bound in their own
        // contexts; the editor's menu prints the editor's.
        let keymap = Keymap::new(vec![
            KeyBinding::new(secondary!("c"), input::Copy, Some("Input")),
            KeyBinding::new("ctrl-shift-c", input::Copy, Some(TERMINAL_CONTEXT)),
            KeyBinding::new(secondary!("i"), AskAgentAboutSelection, Some(FILE_CONTEXT)),
        ]);
        let editor = [FILE_CONTEXT, "Input"];
        let copy = binding_chips_in(&keymap, &input::Copy, &editor).join(" ");
        let ask = binding_chips_in(&keymap, &AskAgentAboutSelection, &editor).join(" ");
        if cfg!(target_os = "macos") {
            assert_eq!(copy, "⌘ C", "Cmd C, never Ctrl C, on a Mac");
            assert_eq!(ask, "⌘ I");
            assert_eq!(keys_name("cmd-enter").as_ref(), "⌘ ⏎");
            assert_eq!(keys_name("cmd-k cmd-s").as_ref(), "⌘ K ⌘ S");
        } else {
            assert_eq!(copy, "Ctrl C");
            assert_eq!(ask, "Ctrl I");
            assert_eq!(keys_name("ctrl-enter").as_ref(), "Ctrl Enter");
        }
        assert_eq!(binding_chips_in(&keymap, &input::Copy, &[TERMINAL_CONTEXT]).join(" "), keys_name("ctrl-shift-c").as_ref());
        assert!(binding_chips_in(&keymap, &input::Paste, &editor).is_empty(), "no binding, no hint");
        // The Files block binds Ctrl X everywhere and, after it, Cmd X on
        // macOS: its menu prints the one bound last (Cmd X on a Mac).
        let files = Keymap::new(vec![
            KeyBinding::new("ctrl-x", crate::panes::explorer::CutEntries, Some("DoveExplorer")),
            KeyBinding::new(secondary!("x"), crate::panes::explorer::CutEntries, Some("DoveExplorer")),
            KeyBinding::new("ctrl-f2", crate::panes::file::ChangeAllOccurrences, Some("DoveFile > Input")),
            KeyBinding::new("shift-alt-f", FormatDocument, Some(FILE_CONTEXT)),
        ]);
        assert_eq!(binding_chips(&files, &crate::panes::explorer::CutEntries).join(" "), keys_name(secondary!("x")).as_ref());
        assert_eq!(binding_chips_in(&files, &crate::panes::file::ChangeAllOccurrences, &editor).join(" "), keys_name("ctrl-f2").as_ref());
        assert_eq!(binding_chips(&files, &FormatDocument).join(" "), keys_name("shift-alt-f").as_ref());
        if cfg!(target_os = "macos") {
            assert_eq!(keys_name("shift-alt-f").as_ref(), "⌥ ⇧ F", "glyphs, not Shift Alt F");
            assert_eq!(keys_name("ctrl-f2").as_ref(), "⌃ F2");
        }
    }
}
