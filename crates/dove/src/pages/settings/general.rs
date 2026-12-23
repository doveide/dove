//! Settings › General (frame "Dove IDE · Settings · General"): starting up,
//! saving files, privacy, and Live Share ("Sharing").

use std::{ops::Range, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::{AnyElement, App, IntoElement as _, Window};
use serde_json::Value;

use crate::kit;
use crate::settings::{
    registry::{Choice, Control, Def, Page, PageDef, Setting},
    store::RowCx,
};

pub const PAGE: PageDef = PageDef {
    id: Page::General,
    title: "General",
    subtitle: "Starting up, saving, updates, and privacy.",
    icon: IconName::Settings,
    settings: SETTINGS,
};

/// What a launch opens (`projects::launch_set`).
pub const ON_OPEN: &str = "general.on_open";
/// Whether dove looks for a newer release when it starts.
pub const CHECK_UPDATES: &str = "general.check_updates";
/// Whether dove relaunches itself as administrator at startup on Windows
/// (`crate::elevate`).
pub const RUN_AS_ADMIN: &str = "general.run_as_admin";
/// Milliseconds without typing before a changed file saves itself; 0: never.
pub const AUTO_SAVE: &str = "files.auto_save";
pub const TRIM_TRAILING: &str = "files.trim_trailing_spaces";
pub const FINAL_NEWLINE: &str = "files.final_newline";
/// Names hidden from Files and search (`files::hidden`).
pub const HIDE: &str = "files.hide";
/// Whether dove offers a prefilled GitHub issue after a crash.
pub const CRASH_REPORTS: &str = "general.crash_reports";
pub const SHARE_NAME: &str = "sharing.name";
pub const SHARE_NETWORK: &str = "sharing.network";

const ON_OPEN_CHOICES: &[Choice] = &[
    Choice::new(Def::Str("reopen"), "Reopen the last projects").desc("Every project that was open, as you left it."),
    Choice::new(Def::Str("last"), "Open the last project").desc("Only the project you were in last."),
    Choice::new(Def::Str("none"), "Start with no project").desc("Pick one from the projects you opened before."),
];

const AUTO_SAVE_CHOICES: &[Choice] = &[
    Choice::new(Def::Int(0), "Off").desc(concat!("Files save when you press ", crate::actions::secondary_name!(), " S.")),
    Choice::new(Def::Int(1000), "After 1 s without typing"),
    Choice::new(Def::Int(3000), "After 3 s without typing"),
    Choice::new(Def::Int(10000), "After 10 s without typing"),
];

const NETWORKS: &[Choice] = &[
    Choice::new(Def::Str("Public"), "Public").desc("Across networks, through an encrypted relay when no direct path can be made."),
    Choice::new(Def::Str("Local"), "Local").desc("Doves on the same network or VPN only."),
];

const CONFLICTS: &[Choice] = &[
    Choice::new(Def::Bool(false), "Coordinate").desc("Dove stops the edit until the agent has agreed on it with the teammate's agent."),
    Choice::new(Def::Bool(true), "Ask me first").desc("The agent waits for you to decide."),
];

pub const SETTINGS: &[Setting] = &[
    Setting::new(ON_OPEN, Page::General, "Starting up", "When Dove opens", Def::Str("reopen"), Control::Select(ON_OPEN_CHOICES))
        .words("startup launch restore session projects"),
    Setting::new(CHECK_UPDATES, Page::General, "Starting up", "Check for updates", Def::Bool(true), Control::Toggle)
        .desc("Looks for a newer Dove when it starts and tells you. Nothing is downloaded or installed.")
        .words("version release upgrade"),
    Setting::new(RUN_AS_ADMIN, Page::General, "Starting up", "Run Dove as administrator", Def::Bool(false), Control::Toggle)
        .desc(
            "The profiler records without asking Windows each time. Windows then blocks dragging files and folders \
             in from File Explorer, and terminals end when Dove closes. Applies the next time Dove starts. Only on an administrator account.",
        )
        .words("admin administrator elevated elevation uac profiler profiling record drag drop explorer terminal daemon")
        .when(admin_account),
    Setting::new(AUTO_SAVE, Page::General, "Files", "Save automatically", Def::Int(0), Control::Select(AUTO_SAVE_CHOICES))
        .desc("Saved files are what agents and the terminal see.")
        .words("autosave delay")
        .project(),
    Setting::new(TRIM_TRAILING, Page::General, "Files", "Remove trailing spaces when saving", Def::Bool(false), Control::Toggle)
        .desc("A project's .editorconfig wins (trim_trailing_whitespace).")
        .words("whitespace trim")
        .project(),
    Setting::new(FINAL_NEWLINE, Page::General, "Files", "End files with a new line", Def::Bool(false), Control::Toggle)
        .desc("A project's .editorconfig wins (insert_final_newline).")
        .words("newline eol final")
        .project(),
    Setting::new(HIDE, Page::General, "Files", "Hide these from Files", Def::Strs(&[".git", "target", "node_modules"]), Control::Chips { add: "Name or pattern" })
        .desc("Still searchable with Include ignored files.")
        .words("exclude ignore explorer tree")
        .project()
        .adds(),
    Setting::new(CRASH_REPORTS, Page::General, "Privacy", "Send crash reports", Def::Bool(true), Control::Toggle)
        .desc("After Dove crashes, it offers to open a GitHub issue with the error filled in. Nothing is sent unless you submit it.")
        .words("crash bug report telemetry"),
    Setting::new(SHARE_NAME, Page::General, "Sharing", "Your name", Def::Str(""), Control::Text { placeholder: "Your git user.name" })
        .desc("What teammates see in Live Share. Empty: your git user.name.")
        .words("live share teammates")
        .legacy("/live_share/name"),
    Setting::new(SHARE_NETWORK, Page::General, "Sharing", "Network", Def::Str("Public"), Control::Segmented(NETWORKS))
        .desc("Public works across networks, through an encrypted relay when no direct path can be made. Local reaches doves on the same network or VPN only.")
        .words("live share relay vpn")
        .legacy("/live_share/network"),
    Setting::new("sharing.conflicts", Page::General, "Sharing", "Conflicting edits", Def::Null, Control::Custom(conflicts))
        .desc("When an agent's edit would change the same lines as a teammate's.")
        .words("live share agents coordinate"),
];

/// Running as administrator is a Windows matter.
/// An administrator's account on Windows: running elevated, or able to be
/// (a standard account can't run Dove as itself with administrator rights).
fn admin_account(_: &App) -> bool {
    cfg!(windows) && (dove_os::process::is_elevated() || dove_os::process::can_elevate())
}

/// Live Share's conflicting-edits choice, kept with the agents' guards.
fn conflicts(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = crate::theme::tokens(cx);
    let ask = dove_agents::native::agent_dir().is_some_and(|dir| dove_agent::guards::team_ask_first(&dir));
    kit::segmented_choices(
        "sharing.conflicts",
        CONFLICTS,
        &Value::Bool(ask),
        &t,
        Rc::new(|value, _, _, cx| {
            let ask = value.as_bool().unwrap_or(false);
            match dove_agents::native::agent_dir() {
                Some(dir) => {
                    if let Err(err) = dove_agent::guards::set_team_ask_first(&dir, ask) {
                        log::warn!("could not save the Live Share conflict setting: {err:#}");
                    }
                }
                None => log::warn!("agents have no configuration folder for the Live Share conflict setting"),
            }
            cx.refresh_windows();
        }),
    )
    .into_any_element()
}

/// Live Share's name and network as set here.
pub fn live_share() -> crate::settings::LiveShareSettings {
    use crate::settings::store::get;
    let name: String = get(SHARE_NAME, None);
    crate::settings::LiveShareSettings {
        name: (!name.trim().is_empty()).then(|| name.trim().to_string()),
        network: get(SHARE_NETWORK, None),
    }
}

/// Hide these from Files, for the project at `root`: what matches a
/// project-relative path (`/` separated) is hidden. A bare name hides that
/// file or folder at any depth; `None`: nothing is hidden.
pub fn hidden(root: Option<&std::path::Path>) -> Option<globset::GlobSet> {
    let names: Vec<String> = crate::settings::store::get(HIDE, root);
    crate::panes::sidebar::find::globs(&names.join(",")).unwrap_or_else(|err| {
        log::warn!("Hide these from Files: {err}");
        None
    })
}

/// `text` with trailing spaces and tabs removed from its lines (`trim`) and
/// ending in a new line (`newline`), as the one replacement that makes it
/// so (byte range of `text`, new text); `None` when nothing changes. The
/// line holding byte `caret` keeps its trailing spaces: saving while typing
/// keeps the space just typed.
pub fn tidied(text: &str, trim: bool, newline: bool, caret: Option<usize>) -> Option<(Range<usize>, String)> {
    let mut out = String::with_capacity(text.len() + 1);
    if trim {
        let mut start = 0;
        for (ix, line) in text.split('\n').enumerate() {
            if ix > 0 {
                out.push('\n');
            }
            let at_caret = caret.is_some_and(|caret| (start..=start + line.len()).contains(&caret));
            out.push_str(if at_caret { line } else { line.trim_end_matches([' ', '\t']) });
            start += line.len() + 1;
        }
    } else {
        out.push_str(text);
    }
    if newline && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if out == text {
        return None;
    }
    // Only ASCII is removed or added, so the shared ends stop on characters.
    let prefix = text.bytes().zip(out.bytes()).take_while(|(a, b)| a == b).count();
    let room = text.len().min(out.len()) - prefix;
    let suffix = text.bytes().rev().zip(out.bytes().rev()).take(room).take_while(|(a, b)| a == b).count();
    Some((prefix..text.len() - suffix, out[prefix..out.len() - suffix].to_string()))
}

/// Where a caret at `caret` lands once `range` is replaced by `new_len` bytes.
pub fn caret_after(caret: usize, range: &Range<usize>, new_len: usize) -> usize {
    if caret <= range.start {
        caret
    } else if caret >= range.end {
        caret - range.end + range.start + new_len
    } else {
        range.start + (caret - range.start).min(new_len)
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    fn apply(text: &str, trim: bool, newline: bool) -> String {
        match tidied(text, trim, newline, None) {
            Some((range, new)) => format!("{}{new}{}", &text[..range.start], &text[range.end..]),
            None => text.to_string(),
        }
    }

    #[test]
    fn saving_trims_line_ends_and_adds_the_last_new_line() {
        assert_eq!(apply("a  \n\tb\t\nc", true, true), "a\n\tb\nc\n");
        assert_eq!(apply("é  \nü", true, false), "é\nü");
        assert_eq!(apply("a  \nb", false, true), "a  \nb\n");
    }

    #[test]
    fn a_tidy_file_and_an_empty_one_are_left_alone() {
        assert_eq!(tidied("a\nb\n", true, true, None), None);
        assert_eq!(tidied("", true, true, None), None);
    }

    #[test]
    fn the_replacement_covers_only_what_changed() {
        let (range, new) = tidied("keep\nx   \nkeep\n", true, true, None).unwrap();
        assert_eq!((range, new.as_str()), (6..9, ""));
    }

    #[test]
    fn the_caret_keeps_its_place() {
        assert_eq!(caret_after(2, &(5..8), 0), 2);
        assert_eq!(caret_after(10, &(5..8), 0), 7);
        assert_eq!(caret_after(7, &(5..8), 1), 6);
    }

    #[test]
    fn saving_while_typing_keeps_the_caret_lines_spaces() {
        let text = "a  \n  let x = \n";
        let (range, new) = tidied(text, true, true, Some(13)).unwrap();
        assert_eq!(format!("{}{new}{}", &text[..range.start], &text[range.end..]), "a\n  let x = \n");
        assert_eq!(tidied("a\n    ", true, false, Some(6)), None);
    }
}
