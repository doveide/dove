//! The macOS menu bar: the dove menu (About, Settings, Services, Hide,
//! Quit), Edit, View and Window, wired to dove's actions.
//!
//! macOS gives an app its standard shortcuts (Cmd+Q, Cmd+H, Cmd+M) through
//! its menu bar, so they are bound here too, for macOS only. A menu item
//! shows the shortcut of its action's binding when the menus are installed.

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::*;

use crate::actions::{
    CloseWindow, CommandPalette, OpenSettings, ToggleExplorer, ToggleGitPanel, ToggleTerminalDock,
};

actions!(dove, [About, Hide, HideOthers, ShowAll, Quit, Minimize, Zoom]);

/// Bind the macOS shortcuts, handle the app-wide actions and install the
/// menu bar. After the keymap: the items show their actions' shortcuts.
pub fn install(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| with_active_window(cx, |window, _| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_active_window(cx, |window, _| window.zoom_window()));
    cx.on_action(|_: &About, cx| {
        with_active_window(cx, |window, cx| {
            let detail = format!("Version {}", crate::crash::VERSION);
            // The answer is only OK: nothing waits on it.
            drop(window.prompt(PromptLevel::Info, "dove", Some(&detail), &["OK"], cx));
        })
    });

    cx.set_menus([
        Menu::new("dove").items([
            MenuItem::action("About dove", About),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide dove", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit dove", Quit),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Command Palette…", CommandPalette),
            MenuItem::separator(),
            MenuItem::action("Explorer", ToggleExplorer),
            MenuItem::action("Git Panel", ToggleGitPanel),
            MenuItem::action("Terminal", ToggleTerminalDock),
        ]),
        // Named "Window", macOS lists the open windows under these items.
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
        ]),
    ]);
}

/// Run `f` on the focused dove window, if there is one.
fn with_active_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App)) {
    if let Some(window) = cx.active_window() {
        window.update(cx, |_, window, cx| f(window, cx)).ok();
    }
}
