//! dove's actions, their key bindings, and the command list the palette shows.

use gpui_kit::assets::IconName;
use gpui_kit::component::dock::{ClosePanel, ToggleZoom};
use gpui_kit::component::kbd::Kbd;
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
        /// The Binary view: the project's open binaries as C, assembly and
        /// bytes (while one is open).
        ShowBinaryView,
        /// Pick a program or library and open it in the Binary view.
        OpenBinaryFile,
        /// The file pane's executable in the Binary view (Ctrl Alt B).
        OpenFileInBinary,
        /// Close the binary in front in the Binary view (Ctrl W there);
        /// the view closes with the last one.
        CloseBinary,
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
        /// Which side the agents panel sits on.
        AgentsPanelRight,
        AgentsPanelLeft,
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
        /// The settings sheet, on MCP servers (an agent's "needs sign-in"
        /// notice).
        OpenMcpSettings,
        /// The settings sheet, on Providers (models and who serves them).
        OpenProvidersSettings,
        /// Settings › Keyboard shortcuts (Ctrl K Ctrl S).
        OpenKeyboardShortcuts,
        /// Sign `gh` in to GitHub, in a terminal (Settings › Git and GitHub).
        SignInToGitHub,
        /// On the Agents board's selected card: open its task (Enter).
        OpenSelectedTask,
        /// On the Agents board's selected card: allow what it asks
        /// (Ctrl Enter).
        AllowSelectedRequest,
        /// dove's documentation, in the browser.
        OpenDocs,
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
        /// The machine code of the function at the file pane's cursor,
        /// beside it, with the loop analysis under it.
        ShowMachineCode,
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
/// Key context of a terminal (`dove_terminal::TerminalView`).
const TERMINAL_CONTEXT: &str = "Terminal";
/// Key context of a file pane showing an executable's card, beside
/// [`FILE_CONTEXT`]: Ctrl Alt B opens it in the Binary view there.
pub const EXECUTABLE_CONTEXT: &str = "DoveExecutable";
/// Key context of the Binary view's panes: Alt Left and Alt Right walk its
/// stops, Ctrl O opens a binary, Ctrl P goes to a function.
pub const BINARY_CONTEXT: &str = "DoveBinary";
/// Key context of a document of the Binary view, inside [`BINARY_CONTEXT`]:
/// its single keys (G, Tab, N, ;, Y, X, Enter, F7, F8; state 24), never
/// while a field in it (a rename in place) has the keys.
pub const BINARY_DOCUMENT_CONTEXT: &str = "BinaryDocument && !Input";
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
        KeyBinding::new(secondary!("5"), ShowBinaryView, None),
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
        KeyBinding::new("alt-left", GoBack, Some(BINARY_CONTEXT)),
        KeyBinding::new("f9", crate::panes::debug::ToggleBreakpoint, Some(BINARY_CONTEXT)),
        KeyBinding::new("alt-right", GoForward, Some(BINARY_CONTEXT)),
        // The Binary view's keys (state 24): the same as Zword's and IDA's.
        KeyBinding::new(secondary!("o"), OpenBinaryFile, Some(BINARY_CONTEXT)),
        KeyBinding::new(secondary!("p"), crate::binary::GoToFunction, Some(BINARY_CONTEXT)),
        KeyBinding::new(secondary!("shift-d"), crate::binary::ShowBookmarks, Some(BINARY_CONTEXT)),
        KeyBinding::new(secondary!("d"), crate::binary::learn::ToggleBookmark, Some(BINARY_CONTEXT)),
        KeyBinding::new(secondary!("y"), crate::binary::learn::KeepHere, Some(BINARY_CONTEXT)),
        KeyBinding::new("g", crate::binary::GoToAddress, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new("tab", crate::binary::ToggleCodeAssembly, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new("n", crate::binary::Rename, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new(";", crate::binary::Comment, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new("y", crate::binary::SetType, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new("x", crate::binary::FindReferences, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new(secondary!("shift-c"), crate::binary::CopyAddress, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new("enter", crate::binary::FollowCall, Some(BINARY_DOCUMENT_CONTEXT)),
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
        // An executable has no blame and nothing to check: Ctrl Alt B
        // opens it in Binary (bound after Blame and Check, which tie with
        // it in the file pane, so this one wins there).
        KeyBinding::new("ctrl-alt-b", OpenFileInBinary, Some(EXECUTABLE_CONTEXT)),
        KeyBinding::new(secondary!("shift-t"), TestProject, None),
        KeyBinding::new(secondary!("alt-t"), RerunFailedTests, None),
        // F5 starts debugging (crate::panes::debug); Run without it is Ctrl+F5.
        KeyBinding::new("ctrl-f5", RunProject, None),
        KeyBinding::new(secondary!("shift-m"), ShowProblems, None),
        KeyBinding::new("f8", NextProblem, None),
        KeyBinding::new("shift-f8", PreviousProblem, None),
        // In a binary document F7 and F8 step through the code (state 24):
        // bound after Next problem, which ties with them there.
        KeyBinding::new("f7", crate::binary::StepInto, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new("f8", crate::binary::StepOver, Some(BINARY_DOCUMENT_CONTEXT)),
        KeyBinding::new("ctrl-alt-d", ShowMachineCode, None),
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
    /// The Binary view's commands (state 11).
    Binary,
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
            CommandGroup::Binary => "Binary",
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

fn spec(group: CommandGroup, label: &str, detail: Option<&str>, icon: IconName, action: impl Action) -> CommandSpec {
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

/// What Run tests says in a project no test runner serves.
pub const NO_TESTS: &str = "no tests here: no test runner found in this project";

/// What Show binary view says while the project has no binary open.
pub const NO_BINARY: &str = "no binary open: open a program or library first";

/// Mark Close binary and the Binary commands that act on one (all but Open
/// a binary…) [`CommandSpec::unavailable`]: the project has no binary open.
/// Show binary view stays: it shows the view's empty state (state 1).
pub fn no_binary(commands: &mut [CommandSpec]) {
    use std::any::TypeId;
    for command in commands {
        let id = command.action.as_any().type_id();
        let needs_one =
            id == TypeId::of::<CloseBinary>() || (command.group == CommandGroup::Binary && id != TypeId::of::<OpenBinaryFile>());
        if command.unavailable.is_none() && needs_one {
            command.unavailable = Some(SharedString::new_static(NO_BINARY));
        }
    }
}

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
        TypeId::of::<OpenMcpSettings>(),
        TypeId::of::<OpenProvidersSettings>(),
        TypeId::of::<OpenKeyboardShortcuts>(),
        TypeId::of::<SignInToGitHub>(),
        TypeId::of::<OpenDocs>(),
        TypeId::of::<SendFeedback>(),
        TypeId::of::<OpenGuardsSettings>(),
        TypeId::of::<OpenToolchainsSettings>(),
        TypeId::of::<StopLiveShare>(),
        TypeId::of::<CopyLiveShareLink>(),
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
        spec(Blocks, "New terminal", Some(shell), IconName::SquareTerminal, NewTerminal),
        spec(Blocks, "Terminal: split right", Some("beside the focused pane"), IconName::Columns2, SplitRight),
        spec(Blocks, "Terminal: split down", Some("below the focused pane"), IconName::Rows2, SplitDown),
        spec(Blocks, "Open markdown preview", Some("rendered view of the active markdown file"), IconName::BookOpen, OpenMarkdownPreview),
        spec(Agents, "New task", None, IconName::Plus, NewTask),
        spec(Agents, "New agent", Some("Flock, in a new block"), IconName::Sparkles, NewAgent),
        spec(Agents, "Chat history", Some("this project's earlier chats, to reopen"), IconName::MessagesSquare, ShowChatHistory),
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
            Some("work with teammates on this repository: their agents and yours coordinate"),
            IconName::Users,
            StartLiveShare,
        ),
        spec(Agents, "Join Live Share…", Some("paste a teammate's link"), IconName::Link, JoinLiveShare),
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
        spec(View, "Settings", Some("theme, material, navigation, toolchains"), IconName::Settings, OpenSettings),
        spec(View, "Guards", Some("what watches the agents: packs, guard files, stats"), IconName::ShieldCheck, OpenGuardsSettings),
        spec(
            View,
            "Toolchains",
            Some("compilers, build tools, language servers: install, update, remove"),
            IconName::Wrench,
            OpenToolchainsSettings,
        ),
        spec(View, "Show welcome / first run", Some("agents, languages, theme, pace and keys"), IconName::Sparkles, ShowFirstRun),
    ]);
    if nest {
        commands.push(spec(View, "All panes", Some("every open pane as a card"), IconName::LayoutGrid, NestOverview));
    }
    commands.extend([
        spec(View, "Toggle explorer", None, IconName::PanelLeft, ToggleExplorer),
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
        spec(View, "Show binary view", Some("the open binaries as C, assembly and bytes"), IconName::Binary, ShowBinaryView),
        // Ctrl K's BINARY group (state 11), in its order.
        spec(Binary, "Open a binary…", None, IconName::FolderOpen, OpenBinaryFile),
        spec(Binary, "Go to address…", None, IconName::MapPin, crate::binary::GoToAddress),
        spec(Binary, "Go to function…", None, IconName::SquareFunction, crate::binary::GoToFunction),
        spec(Binary, "Find a constant…", None, IconName::Hash, crate::binary::FindConstant),
        spec(Binary, "Find bytes…", None, IconName::Binary, crate::binary::FindBytes),
        spec(Binary, "Compare with another build…", None, IconName::ArrowLeftRight, crate::binary::CompareBuilds),
        spec(Binary, "Name library functions", None, IconName::LibraryBig, crate::binary::NameLibraryFunctions),
        spec(Binary, "Load debug info…", None, IconName::FingerprintPattern, crate::binary::LoadDebugInfo),
        spec(Binary, "Ask AI about this function", None, IconName::Sparkles, crate::binary::AskAboutFunction),
        spec(Build, "Emulate this function", None, IconName::Play, crate::pages::binary::emulate::EmulateFunction),
        spec(File, "Close binary", Some("the binary in front in the Binary view, and its documents"), IconName::X, CloseBinary),
        spec(View, "All bookmarks", Some("the bookmarks of the binary in front"), IconName::Bookmark, crate::binary::ShowBookmarks),
        spec(
            View,
            "Bookmark",
            Some("the place you are at in the binary, or remove its bookmark"),
            IconName::Bookmark,
            crate::binary::learn::ToggleBookmark,
        ),
        spec(Git, "Flow board", Some("issues, TODO.md, branches and PRs by workflow stage"), IconName::Workflow, OpenFlowBoard),
        spec(Git, "Switch branch…", Some("the branch menu: switch, stash and switch, agents' branches"), IconName::GitBranch, ShowBranches),
        spec(Git, "New branch…", Some("from here, taking your changes along"), IconName::GitBranch, NewBranch),
        spec(Git, "Blame", Some("who last changed each line of this file"), IconName::RotateCcwClock, ToggleBlame),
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
        spec(
            Build,
            "Show machine code",
            Some("the function at the cursor, built: its instructions beside the source"),
            IconName::Cpu,
            ShowMachineCode,
        ),
    ]);
    for theme in ThemeId::ALL {
        let (icon, description) = match theme {
            ThemeId::Dark => (IconName::Moon, "dark grey"),
            ThemeId::Light => (IconName::Sun, "light grey"),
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
    fn ctrl_alt_b_opens_an_executable_in_binary_and_blames_other_files() {
        let file = ["Root", "DoveWorkspace", FILE_CONTEXT];
        let executable = ["Root", "DoveWorkspace", "DoveFile DoveExecutable"];
        assert_eq!(action_for("ctrl-alt-b", &executable), Some("dove::OpenFileInBinary"));
        assert_ne!(action_for("ctrl-alt-b", &file), Some("dove::OpenFileInBinary"), "other files keep their Ctrl Alt B");
        assert_eq!(action_for(secondary!("5"), &file), Some("dove::ShowBinaryView"));
        let binary = ["Root", "DoveWorkspace", BINARY_CONTEXT];
        assert_eq!(action_for("alt-left", &binary), Some("dove::GoBack"));
        assert_eq!(action_for("alt-right", &binary), Some("dove::GoForward"));
        assert_eq!(action_for("alt-left", &file), None, "Alt Left is the editor's elsewhere");
        assert_eq!(action_for(secondary!("w"), &binary), Some("dock::ClosePanel"), "Close takes the document in front");
        assert_eq!(action_for(secondary!("w"), &file), Some("dock::ClosePanel"));
        assert_eq!(action_for(secondary!("o"), &binary), Some("dove::OpenBinaryFile"));
        assert_eq!(action_for(secondary!("p"), &binary), Some("binary::GoToFunction"), "Go to function, not Find a file");
        let document = ["Root", "DoveWorkspace", "DoveBinary BinaryDocument"];
        assert_eq!(action_for("g", &document), Some("binary::GoToAddress"));
        assert_eq!(action_for("tab", &document), Some("binary::ToggleCodeAssembly"));
        assert_eq!(action_for("g", &binary), None, "the sidebar's filter takes G as text");
        // State 24's single keys, in a document and in the C or assembly
        // that has the focus there (F8 is Next problem everywhere else, and
        // a binding without a context matches as deep as the focus); a field
        // in it (a rename in place) takes them as text.
        let code = ["Root", "DoveWorkspace", "DoveBinary BinaryDocument", "BinaryDocument BinaryCode"];
        let assembly = ["Root", "DoveWorkspace", "DoveBinary BinaryDocument", "BinaryDocument BinaryAssembly"];
        for stack in [&document[..], &code[..], &assembly[..]] {
            for (keys, action) in [
                ("n", "binary::Rename"),
                (";", "binary::Comment"),
                ("y", "binary::SetType"),
                ("x", "binary::FindReferences"),
                (secondary!("shift-c"), "binary::CopyAddress"),
                ("enter", "binary::FollowCall"),
                ("tab", "binary::ToggleCodeAssembly"),
                ("f7", "binary::StepInto"),
                ("f8", "binary::StepOver"),
            ] {
                assert_eq!(action_for(keys, stack), Some(action), "{keys} in {stack:?}");
            }
        }
        let field = ["Root", "DoveWorkspace", "DoveBinary BinaryDocument", "BinaryDocument BinaryCode", "Input"];
        for keys in ["n", "g", "y", "x", ";"] {
            assert_ne!(action_for(keys, &field).map(|name| name.starts_with("binary::")), Some(true), "{keys} types in a field");
        }
        assert_eq!(action_for("f8", &file), Some("dove::NextProblem"), "F8 is the next problem elsewhere");
        assert_eq!(action_for(secondary!("shift-d"), &binary), Some("binary::ShowBookmarks"));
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
