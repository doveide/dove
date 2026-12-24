//! dove's menus: File, Edit, Selection, View, Go, Run, Terminal, Flock and
//! Help, one list for every platform, each item one of dove's actions (so
//! it shows that action's shortcut and is greyed where the action has no
//! handler).
//!
//! Who draws them is the platform's: macOS in its menu bar, under the
//! application menu it expects ([`macos`]); everywhere else the dove mark's
//! menu has them as submenus ([`mark_menu`]), after the places visited most.

use gpui_kit::assets::IconName;
use gpui_kit::base::input::{AddCursorAbove, AddCursorBelow};
use gpui_kit::component::{
    GlobalState,
    dock::ToggleZoom,
    input::{Copy, Cut, GoToDefinition, Paste, Redo, Replace, Search, SelectAll, Undo},
    menu::PopupMenu,
};
use gpui_kit::*;

use crate::{
    actions::*,
    panes::debug::{RestartDebugging, ShowDebug, StartDebugging, StopDebugging, ToggleBreakpoint},
    project::NoticeLevel,
    projects::ProjectSwitcher,
};

actions!(dove, [About, Quit, InstallCommand]);

/// Whether the window draws the menus itself: not where the system has a
/// menu bar for them.
pub fn in_window() -> bool {
    !cfg!(target_os = "macos")
}

/// Handle the app-wide actions and install the menus. After the keymap: the
/// items show their actions' shortcuts.
pub fn install(cx: &mut App) {
    // Every window asks first about its unsaved files and agents at work.
    cx.on_action(|_: &Quit, cx| crate::projects::quit_then(|cx| cx.quit(), cx));
    cx.on_action(|_: &About, cx| {
        with_active_window(cx, |window, cx| {
            let detail = format!("Version {}", crate::crash::VERSION);
            // The answer is only OK: nothing waits on it.
            drop(window.prompt(PromptLevel::Info, "dove", Some(&detail), &["OK"], cx));
        })
    });
    cx.on_action(|_: &InstallCommand, cx| install_command(cx));
    cx.on_action(|_: &CheckForUpdates, cx| {
        cx.defer(|cx| with_target_window(cx, |window, cx| crate::shell::updates::check_now_interactive(window, cx)));
    });
    cx.on_action(|_: &WhatsNew, cx| {
        cx.defer(|cx| with_target_window(cx, |window, cx| crate::shell::updates::open_whats_new(window, cx)));
    });
    #[cfg(target_os = "macos")]
    macos::bind(cx);
    // The dove mark's menu reads them from gpui-component.
    GlobalState::global_mut(cx).set_app_menus(menus().into_iter().map(Menu::owned).collect());
    cx.set_menus(menus());
}

fn menus() -> Vec<Menu> {
    use MenuItem as Item;
    let mut file = vec![
        Item::action("Open File…", FileFinder),
        Item::action("Open Folder…", OpenFolder),
        Item::separator(),
        Item::action("Save", SaveFile),
        Item::action("Save All", SaveAll),
        Item::action("Revert File", RevertFile),
        Item::action("Reload from Disk", ReloadFromDisk),
        Item::action("Close File", CloseFile),
    ];
    let mut help = vec![
        Item::action("Welcome", ShowFirstRun),
        Item::separator(),
        Item::action("Check for Updates…", CheckForUpdates),
        Item::action("What's New", WhatsNew),
    ];
    // macOS keeps these in the application menu.
    if in_window() {
        file.extend([
            Item::action("Close Window", CloseWindow),
            Item::separator(),
            Item::action("Settings…", OpenSettings),
            Item::separator(),
            Item::action("Exit", Quit),
        ]);
        help.extend([Item::separator(), Item::action("Install \"dove\" Command…", InstallCommand), Item::action("About dove", About)]);
    }
    let mut menus = vec![
        Menu::new("File").items(file),
        Menu::new("Edit").items([
            Item::os_action("Undo", Undo, OsAction::Undo),
            Item::os_action("Redo", Redo, OsAction::Redo),
            Item::separator(),
            Item::os_action("Cut", Cut, OsAction::Cut),
            Item::os_action("Copy", Copy, OsAction::Copy),
            Item::os_action("Paste", Paste, OsAction::Paste),
            Item::separator(),
            Item::action("Find", Search),
            Item::action("Replace", Replace),
            Item::separator(),
            Item::action("Rename Symbol", RenameSymbol),
            Item::action("Format Document", FormatDocument),
        ]),
        Menu::new("Selection").items([
            Item::os_action("Select All", SelectAll, OsAction::SelectAll),
            Item::separator(),
            Item::action("Add Cursor Above", AddCursorAbove),
            Item::action("Add Cursor Below", AddCursorBelow),
            Item::action("Add Next Occurrence", crate::panes::file::AddNextOccurrence),
        ]),
        Menu::new("View").items([
            Item::action("Command Palette…", CommandPalette),
            Item::action("Commands…", CommandList),
            Item::separator(),
            Item::action("Explorer", ToggleExplorer),
            Item::action("Git Panel", ToggleGitPanel),
            Item::action("Problems", ShowProblems),
            Item::action("Tests", ShowTests),
            Item::action("Debugger", ShowDebug),
            Item::separator(),
            Item::action("Code", ShowCodeView),
            Item::action("Changes", ShowChangesView),
            Item::action("Flow Board", OpenFlowBoard),
            Item::action("Pull Requests", OpenPullRequests),
            Item::action("Profiler", ShowProfiler),
            Item::separator(),
            Item::action("Left Side", ToggleLeftDock),
            Item::action("Bottom Panel", ToggleTerminalDock),
            Item::action("Right Side", ToggleRightDock),
            Item::action("All Panes", NestOverview),
            Item::action("Maximize Pane", ToggleZoom),
            Item::action("Reset Layout", ResetLayout),
        ]),
        Menu::new("Go").items([
            Item::action("Back", GoBack),
            Item::action("Forward", GoForward),
            Item::separator(),
            Item::action("Go to File…", FileFinder),
            Item::action("Go to Symbol in File…", GoToSymbol),
            Item::action("Go to Symbol in Project…", GoToProjectSymbol),
            Item::separator(),
            Item::action("Go to Definition", GoToDefinition),
            Item::action("Go to Type Definition", GoToTypeDefinition),
            Item::action("Go to Implementation", GoToImplementation),
            Item::action("Find References", FindReferences),
            Item::separator(),
            Item::action("Next Problem", NextProblem),
            Item::action("Previous Problem", PreviousProblem),
        ]),
        Menu::new("Run").items([
            Item::action("Start Debugging", StartDebugging),
            Item::action("Run Without Debugging", RunProject),
            Item::action("Stop Debugging", StopDebugging),
            Item::action("Restart Debugging", RestartDebugging),
            Item::action("Toggle Breakpoint", ToggleBreakpoint),
            Item::separator(),
            Item::action("Build", BuildProject),
            Item::action("Check", CheckProject),
            Item::action("Test", TestProject),
            Item::action("Rerun Failed Tests", RerunFailedTests),
            Item::action("Stop Build", StopBuild),
            Item::separator(),
            Item::action("Profile", ProfileProject),
        ]),
        Menu::new("Terminal").items([
            Item::action("New Terminal", NewTerminal),
            Item::action("Split Right", SplitRight),
            Item::action("Split Down", SplitDown),
            Item::action("Terminal Here", OpenTerminalHere),
        ]),
        Menu::new("Flock").items([
            Item::action("New Agent", NewAgent),
            Item::action("Running Agents", ShowAgents),
            Item::action("Agents Manager", OpenAgentsManager),
            Item::action("Chat History", ShowChatHistory),
            Item::action("Import Sessions…", ImportSessions),
            Item::action("Back Up Sessions…", BackupSessions),
            Item::action("Orchestration", OrchestrationView),
            Item::separator(),
            Item::action("Edit Flock Flow…", EditFlockFlow),
            Item::separator(),
            Item::action("Start Live Share", StartLiveShare),
            Item::action("Join Live Share…", JoinLiveShare),
            Item::action("Team", ShowTeam),
            Item::action("Copy Live Share Link", CopyLiveShareLink),
            Item::action("Stop Live Share", StopLiveShare),
        ]),
    ];
    #[cfg(target_os = "macos")]
    {
        menus.insert(0, macos::app_menu());
        menus.push(macos::window_menu());
    }
    menus.push(Menu::new("Help").items(help));
    menus
}

/// The dove mark's menu: the places visited most (settings, the palette,
/// projects, Flock's views) and, where the window draws dove's menus, each of
/// them as a submenu. Its items act on `focused`, what had focus before the
/// press that opened it (the menu takes focus), and show their shortcuts
/// there. Without it (opened from the keyboard, or nothing had focus) they
/// act from the menu, inside the workspace, as from the `mark` button. Either
/// way an item is greyed where nothing handles it, as in a menu bar.
pub fn mark_menu(
    menu: PopupMenu,
    focused: Option<FocusHandle>,
    mark: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let from = focused.clone().unwrap_or_else(|| mark.clone());
    let mut menu = match focused {
        Some(focused) => menu.action_context(focused),
        None => menu,
    };
    menu = item(menu, &from, "Settings…", Some(IconName::Settings), Box::new(OpenSettings), window, cx);
    menu = item(menu, &from, "Command Palette…", Some(IconName::Command), Box::new(CommandPalette), window, cx);
    menu = item(menu, &from, "Projects…", Some(IconName::FolderKanban), Box::new(ProjectSwitcher), window, cx);
    menu = menu.separator();
    menu = item(menu, &from, "Agents Manager", Some(IconName::LayoutDashboard), Box::new(OpenAgentsManager), window, cx);
    menu = item(menu, &from, "Chat History", Some(IconName::MessagesSquare), Box::new(ShowChatHistory), window, cx);
    menu = item(menu, &from, "Edit Flock Flow…", Some(IconName::Workflow), Box::new(EditFlockFlow), window, cx);
    if !in_window() {
        return menu;
    }
    let menus: Vec<OwnedMenuItem> = GlobalState::global(cx).app_menus().iter().cloned().map(OwnedMenuItem::Submenu).collect();
    add_items(menu.separator(), &menus, &from, window, cx)
}

/// `items` into `menu`, each submenu opening beside it.
fn add_items(
    mut menu: PopupMenu,
    items: &[OwnedMenuItem],
    from: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for entry in items {
        menu = match entry {
            OwnedMenuItem::Action { name, action, .. } => item(menu, from, name.clone(), None, action.boxed_clone(), window, cx),
            OwnedMenuItem::Separator => menu.separator(),
            OwnedMenuItem::Submenu(submenu) => {
                let (items, from) = (submenu.items.clone(), from.clone());
                menu.submenu(submenu.name.clone(), window, cx, move |menu, window, cx| add_items(menu, &items, &from, window, cx))
            }
            // The system's own menus (Services) are macOS's, in its menu bar.
            OwnedMenuItem::SystemMenu(_) => menu,
        };
    }
    menu
}

/// `action` under `label`, greyed where nothing handles it from `from`:
/// neither the views along its path nor the app (Exit, About, the debugger;
/// asked while this window builds the menu, the app can't look into the
/// window, so it answers from its own handlers only).
fn item(
    menu: PopupMenu,
    from: &FocusHandle,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    action: Box<dyn Action>,
    window: &Window,
    cx: &mut App,
) -> PopupMenu {
    let handled = window.is_action_available_in(action.as_ref(), from) || cx.is_action_available(action.as_ref());
    match icon {
        Some(icon) => menu.menu_with_icon_and_disabled(label, icon, action, !handled),
        None => menu.menu_with_disabled(label, action, !handled),
    }
}

/// Put the `dove` command where new terminals find it
/// ([`dove_os::cli::install`]) and say how that went.
fn install_command(cx: &mut App) {
    cx.spawn(async move |cx| {
        // Off the main thread: macOS may wait on the password prompt.
        let result = cx.background_executor().spawn(async { dove_os::cli::install("dove") }).await;
        let (level, text) = match result {
            // The password prompt was cancelled: nothing to say.
            Ok(None) => return,
            Ok(Some(installed)) if installed.on_path => (
                NoticeLevel::Success,
                format!("Installed the dove command ({}): run `dove .` in a new terminal", installed.at.display()),
            ),
            Ok(Some(installed)) => (
                NoticeLevel::Success,
                format!(
                    "Installed the dove command ({}). Add {} to your PATH (most systems do at the next login), then run `dove .` in a terminal",
                    installed.at.display(),
                    installed.at.parent().unwrap_or(&installed.at).display(),
                ),
            ),
            Err(err) => (NoticeLevel::Error, format!("Couldn't install the dove command: {err}")),
        };
        cx.update(|cx| notify(cx, level, text));
    })
    .detach();
}

/// Toast `text` on the active project window, else on the first one: the
/// password prompt may have taken the focus. Never on the desktop dock's
/// or another helper window. (A native alert doesn't show in dove.)
fn notify(cx: &mut App, level: NoticeLevel, text: String) {
    let projects = crate::projects::project_windows(cx);
    let window = cx.active_window().filter(|window| projects.contains(window)).or_else(|| projects.first().copied());
    if let Some(window) = window {
        window.update(cx, |_, window, cx| crate::workspace::notify(window, cx, level, text)).ok();
    }
}

/// Run `f` on the focused dove window, if there is one.
fn with_active_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App)) {
    if let Some(window) = cx.active_window() {
        window.update(cx, |_, window, cx| f(window, cx)).ok();
    }
}

/// Run `f` on the focused project window, else the first project window, else
/// any active window (so app-menu clicks when no project window has focus still
/// open update dialogs).
fn with_target_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App)) {
    let projects = crate::projects::project_windows(cx);
    let target =
        cx.active_window().filter(|window| projects.contains(window)).or_else(|| projects.first().copied()).or_else(|| cx.active_window());
    if let Some(window) = target {
        window.update(cx, |_, window, cx| f(window, cx)).ok();
    }
}

/// What only macOS has: the application menu (About, Settings, Install
/// "dove" Command, Services, Hide, Quit), the Window menu, and the
/// shortcuts an app gets through them (Cmd+Q, Cmd+H, Cmd+M).
#[cfg(target_os = "macos")]
mod macos {
    use gpui_kit::*;

    use super::{About, InstallCommand, Quit, with_active_window};
    use crate::actions::{CheckForUpdates, CloseWindow, OpenSettings, WhatsNew};

    actions!(dove, [Hide, HideOthers, ShowAll, Minimize, Zoom]);

    pub fn bind(cx: &mut App) {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-alt-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
        ]);
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.on_action(|_: &Minimize, cx| with_active_window(cx, |window, _| window.minimize_window()));
        cx.on_action(|_: &Zoom, cx| with_active_window(cx, |window, _| window.zoom_window()));
    }

    pub fn app_menu() -> Menu {
        Menu::new("dove").items([
            MenuItem::action("About dove", About),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::action("What's New", WhatsNew),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Install \"dove\" Command…", InstallCommand),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide dove", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit dove", Quit),
        ])
    }

    /// Named "Window", macOS lists the open windows under these items.
    pub fn window_menu() -> Menu {
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
        ])
    }
}
