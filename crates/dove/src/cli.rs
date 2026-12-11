//! The `dove` command, as `code` and `zed` work in a terminal: `dove [FOLDER]`
//! hands the folder to the running dove (`projects::instance`), or starts dove
//! apart from the terminal and returns, so closing the terminal or pressing
//! Ctrl+C there doesn't take dove with it.
//!
//! The command is dove's own binary, so it can't drift from the app:
//! - Packages put it on the PATH: the Homebrew cask
//!   (`Casks/dove.rb` in doveide/homebrew-tap), the Windows installer's PATH task.
//!   Otherwise (a `.dmg`, an AppImage, a zip) Install "dove" Command in the
//!   menus does ([`dove_os::cli::install`], `app_menu.rs`).
//! - Starting apart is [`dove_os::spawn::start_apart`]: LaunchServices
//!   (`open -a`) inside a macOS app bundle, as the Dock does; elsewhere on
//!   Unix a process group of its own.
//! - Windows: release builds are GUI programs, which shells don't wait for
//!   and which start with nowhere to print
//!   ([`dove_os::process::attach_parent_console`]).

use std::path::Path;

use crate::projects::instance::Args;

/// Start dove apart from this terminal and say whether it did; the caller
/// then exits. Only for a release build started from a terminal (stdin is a
/// tty) without `--foreground`: Finder, the Dock, scripts and `cargo run` run
/// in place. A start that fails says so and runs here.
pub fn detach(args: &Args, cwd: &Path) -> bool {
    use std::io::IsTerminal as _;
    if cfg!(debug_assertions) || args.foreground || !std::io::stdin().is_terminal() {
        return false;
    }
    let forwarded = crate::projects::instance::relaunch_args(args, cwd);
    match dove_os::spawn::start_apart(&forwarded, args.new_instance) {
        Ok(()) => true,
        // A Windows GUI program never held the terminal.
        Err(dove_os::Error::Unsupported(_)) => false,
        Err(err) => {
            eprintln!("dove: couldn't start apart from this terminal ({err}); running here");
            false
        }
    }
}
