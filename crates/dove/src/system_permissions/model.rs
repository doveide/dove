//! What each macOS permission's row says and offers, as plain data (no
//! GPUI and no system calls), so it is tested on every OS.

use std::collections::HashSet;

use dove_os::privacy::{Permission, Status};

/// The rows' sections, in order, and the permissions in each.
pub const SECTIONS: [(&str, &[Permission]); 3] = [
    #[cfg(feature = "voice")]
    ("Notifications and voice", &[Permission::Notifications, Permission::Microphone]),
    #[cfg(not(feature = "voice"))]
    ("Notifications", &[Permission::Notifications]),
    ("Computer use", &[Permission::Accessibility, Permission::ScreenRecording]),
    ("Files and tools", &[Permission::FullDiskAccess, Permission::DeveloperTools]),
];

pub fn title(permission: Permission) -> &'static str {
    match permission {
        Permission::Notifications => "Notifications",
        Permission::Microphone => "Microphone",
        Permission::Accessibility => "Accessibility",
        Permission::ScreenRecording => "Screen Recording",
        Permission::FullDiskAccess => "Full Disk Access",
        Permission::DeveloperTools => "Developer Tools",
    }
}

/// What Dove does with it, as the row says it.
pub fn reason(permission: Permission) -> &'static str {
    match permission {
        Permission::Notifications => "Hear when an agent finishes or needs you while you're in another app.",
        Permission::Microphone => "Talk to Dove with push-to-talk.",
        Permission::Accessibility => "Agents can click, type and read other apps when you let them use your Mac.",
        Permission::ScreenRecording => "Agents can see other apps' windows when you let them use your Mac.",
        Permission::FullDiskAccess => {
            "Agents and the terminal work in Documents, Desktop, Downloads and other apps' data without a prompt each time."
        }
        Permission::DeveloperTools => "Programs you build and run from Dove start without macOS's security scan slowing them down.",
    }
}

/// Its name in the stored list of permissions seen on.
pub fn key(permission: Permission) -> &'static str {
    match permission {
        Permission::Notifications => "notifications",
        Permission::Microphone => "microphone",
        Permission::Accessibility => "accessibility",
        Permission::ScreenRecording => "screen_recording",
        Permission::FullDiskAccess => "full_disk_access",
        Permission::DeveloperTools => "developer_tools",
    }
}

/// The enabled permission `key` names.
pub fn from_key(key: &str) -> Option<Permission> {
    listed().find(|permission| self::key(*permission) == key)
}

/// Permissions exposed by this Dove build, in row order.
pub(super) fn listed() -> impl Iterator<Item = Permission> {
    SECTIONS.iter().flat_map(|(_, permissions)| permissions.iter().copied())
}

/// Whether Dove works fine without it (the row says "Optional"): all but
/// Notifications and the microphone, which features ask for as they run.
pub fn optional(permission: Permission) -> bool {
    permission != Permission::Notifications && !(cfg!(feature = "voice") && permission == Permission::Microphone)
}

/// Whether macOS applies it only once Dove restarts.
pub fn needs_restart(permission: Permission) -> bool {
    permission == Permission::ScreenRecording
}

/// The status chip of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    On,
    Off,
    NotAsked,
    Unknown,
}

impl Chip {
    pub fn label(self) -> &'static str {
        match self {
            Chip::On => "On",
            Chip::Off => "Off",
            Chip::NotAsked => "Not asked",
            Chip::Unknown => "Unknown",
        }
    }
}

/// What a row's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Bring up macOS's own prompt.
    Ask,
    /// Open the permission's pane of System Settings.
    OpenSettings,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Ask => "Allow",
            Action::OpenSettings => "Open Settings",
        }
    }
}

/// What a permission's row shows: its chip, its button (none once on) and
/// a note under the reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub chip: Chip,
    pub action: Option<Action>,
    pub note: Option<&'static str>,
}

impl Row {
    /// The row at `status`; `asked`: its button was clicked since launch.
    /// macOS shows the Accessibility and Screen Recording prompts once and
    /// can't say whether they were refused, so after a click those offer
    /// System Settings.
    pub fn new(permission: Permission, status: Status, asked: bool) -> Self {
        let prompt = permission.has_prompt() && (permission.tells_refused() || !asked);
        let (chip, action) = match status {
            Status::Granted => (Chip::On, None),
            Status::NotAsked if prompt => (Chip::NotAsked, Some(Action::Ask)),
            Status::NotAsked | Status::Denied => (Chip::Off, Some(Action::OpenSettings)),
            Status::Unknown => (Chip::Unknown, Some(Action::OpenSettings)),
        };
        // macOS has no prompt for these and lists an app only once the user
        // adds it, so the pane may not show Dove at all.
        let note = if !permission.reported() {
            Some("Click + under the list and choose Dove. macOS doesn't tell apps whether this one is on.")
        } else if !permission.has_prompt() && status != Status::Granted {
            Some(
                "Dove not in the list? Click + under it and choose Dove. Already on there? That's for another build of Dove: remove it with −, then add Dove again.",
            )
        } else if needs_restart(permission) && status != Status::Granted && asked {
            Some("Once it's on, restart Dove: macOS applies it then. Dove not in the list? Click + under it and choose Dove.")
        } else {
            None
        };
        Self { chip, action, note }
    }
}

/// Whether the first launch's Permissions step is answered: every
/// permission Dove needs (not the optional ones) is on, or every row is on
/// or had its button clicked (`acted`). Never with nothing listed.
pub fn answered(statuses: &[(Permission, Status)], acted: &HashSet<Permission>) -> bool {
    let granted = |status: Status| status == Status::Granted;
    !statuses.is_empty()
        && (statuses.iter().all(|(permission, status)| optional(*permission) || granted(*status))
            || statuses.iter().all(|(permission, status)| granted(*status) || acted.contains(permission)))
}

/// A check's statuses against `stored`, the permissions last seen on (by
/// [`key`]): the list to store now, and those that were on and now are
/// off, with their status (macOS forgets an app's permissions when a new
/// build of it is signed differently). An unknown status neither adds nor
/// removes, and keys this Dove doesn't know are kept.
pub fn compare_granted(stored: &[String], statuses: &[(Permission, Status)]) -> (Vec<String>, Vec<(Permission, Status)>) {
    let mut granted = stored.to_vec();
    let mut lost = Vec::new();
    for &(permission, status) in statuses {
        let key = key(permission);
        let was_on = stored.iter().any(|stored| stored == key);
        match status {
            Status::Granted if !was_on => granted.push(key.to_string()),
            Status::NotAsked | Status::Denied if was_on => {
                granted.retain(|stored| stored != key);
                lost.push((permission, status));
            }
            _ => {}
        }
    }
    (granted, lost)
}

/// The title and the message of the notice that macOS turned off `lost`.
pub fn lost_notice(lost: &[Permission]) -> (String, &'static str) {
    let titles: Vec<&str> = lost.iter().map(|permission| title(*permission)).collect();
    let named = match titles.split_last() {
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    };
    let message = if lost.len() > 1 {
        "This happens when Dove is updated or reinstalled. Turn them on again."
    } else {
        "This happens when Dove is updated or reinstalled. Turn it on again."
    };
    (format!("macOS turned off Dove's permission for {named}"), message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_permission_is_in_one_section_and_has_its_own_key() {
        let listed: Vec<_> = listed().collect();
        let unique: HashSet<_> = listed.iter().copied().collect();
        assert_eq!(listed.len(), unique.len());
        for permission in Permission::ALL {
            let supported = permission != Permission::Microphone || cfg!(feature = "voice");
            assert_eq!(unique.contains(&permission), supported);
            assert_eq!(from_key(key(permission)), supported.then_some(permission));
        }
        assert_eq!(from_key("from_a_later_dove"), None);
    }

    #[test]
    fn a_permission_seen_on_and_now_off_is_lost_once() {
        let stored: Vec<String> = ["notifications", "accessibility", "from_a_later_dove"].map(String::from).to_vec();
        let statuses = [
            (Permission::Notifications, Status::Granted),
            (Permission::Accessibility, Status::NotAsked),
            (Permission::FullDiskAccess, Status::Granted),
            (Permission::DeveloperTools, Status::Unknown),
        ];
        let (granted, lost) = compare_granted(&stored, &statuses);
        assert_eq!(lost, [(Permission::Accessibility, Status::NotAsked)]);
        assert_eq!(granted, ["notifications", "from_a_later_dove", "full_disk_access"]);
        // Once stored, the next check has nothing to say.
        assert_eq!(compare_granted(&granted, &statuses), (granted.clone(), Vec::new()));
        // Switched off by the user counts too.
        let denied = [(Permission::Notifications, Status::Denied)];
        assert_eq!(compare_granted(&stored, &denied).1, [(Permission::Notifications, Status::Denied)]);
        // Unknown neither adds nor removes.
        let unknown = [(Permission::Notifications, Status::Unknown), (Permission::FullDiskAccess, Status::Unknown)];
        assert_eq!(compare_granted(&stored, &unknown), (stored.clone(), Vec::new()));
        // Never seen on: nothing lost.
        assert_eq!(compare_granted(&[], &statuses).1, []);
    }

    #[test]
    fn the_lost_notice_names_what_macos_turned_off() {
        assert_eq!(
            lost_notice(&[Permission::Notifications]),
            (
                "macOS turned off Dove's permission for Notifications".to_string(),
                "This happens when Dove is updated or reinstalled. Turn it on again."
            )
        );
        let (title, message) = lost_notice(&[Permission::Notifications, Permission::ScreenRecording, Permission::Accessibility]);
        assert_eq!(title, "macOS turned off Dove's permission for Notifications, Screen Recording and Accessibility");
        assert!(message.ends_with("Turn them on again."));
    }

    #[test]
    fn only_enabled_permissions_can_hold_up_first_launch() {
        let statuses: Vec<_> = listed()
            .map(|permission| {
                let status = if permission == Permission::Notifications { Status::Granted } else { Status::NotAsked };
                (permission, status)
            })
            .collect();
        let none = HashSet::new();
        assert!(!answered(&[], &none));
        assert_eq!(answered(&statuses, &none), !cfg!(feature = "voice"));

        // A no-voice build should leave the mic's previous grant alone so
        // switching builds doesn't create a spurious lost-permission notice.
        #[cfg(not(feature = "voice"))]
        {
            let stored = ["microphone".to_string(), "notifications".to_string()];
            assert_eq!(compare_granted(&stored, &statuses), (stored.to_vec(), Vec::new()));
        }
    }

    #[cfg(feature = "voice")]
    #[test]
    fn the_first_launch_step_is_answered_once_each_row_is_on_or_clicked() {
        let listed = |statuses: [Status; 3]| -> Vec<(Permission, Status)> {
            [Permission::Notifications, Permission::Microphone, Permission::FullDiskAccess].into_iter().zip(statuses).collect()
        };
        let none = HashSet::new();
        // The two Dove needs are on; the optional one doesn't count.
        assert!(answered(&listed([Status::Granted, Status::Granted, Status::NotAsked]), &none));
        let mic_off = listed([Status::Granted, Status::Denied, Status::NotAsked]);
        assert!(!answered(&mic_off, &none));
        // Or every row without a check had its button clicked.
        assert!(!answered(&mic_off, &HashSet::from([Permission::Microphone])));
        assert!(answered(&mic_off, &HashSet::from([Permission::Microphone, Permission::FullDiskAccess])));
    }

    #[cfg(feature = "voice")]
    #[test]
    fn a_permission_with_a_prompt_asks_until_macos_has_an_answer() {
        let row = Row::new(Permission::Microphone, Status::NotAsked, false);
        assert_eq!((row.chip, row.action), (Chip::NotAsked, Some(Action::Ask)));
        // The microphone's prompt can be asked again until it is answered.
        assert_eq!(Row::new(Permission::Microphone, Status::NotAsked, true).action, Some(Action::Ask));
        let row = Row::new(Permission::Microphone, Status::Denied, false);
        assert_eq!((row.chip, row.action), (Chip::Off, Some(Action::OpenSettings)));
        assert_eq!(Row::new(Permission::Notifications, Status::Granted, true), Row { chip: Chip::On, action: None, note: None });
    }

    #[test]
    fn computer_use_prompts_once_then_opens_settings() {
        for permission in [Permission::Accessibility, Permission::ScreenRecording] {
            assert_eq!(Row::new(permission, Status::NotAsked, false).action, Some(Action::Ask));
            let row = Row::new(permission, Status::NotAsked, true);
            assert_eq!((row.chip, row.action), (Chip::Off, Some(Action::OpenSettings)));
        }
        assert_eq!(
            Row::new(Permission::ScreenRecording, Status::NotAsked, true).note,
            Some("Once it's on, restart Dove: macOS applies it then. Dove not in the list? Click + under it and choose Dove.")
        );
        assert_eq!(Row::new(Permission::ScreenRecording, Status::Granted, true).note, None);
        assert_eq!(Row::new(Permission::Accessibility, Status::NotAsked, true).note, None);
    }

    #[test]
    fn a_permission_without_a_prompt_only_opens_settings() {
        for status in [Status::NotAsked, Status::Denied] {
            let row = Row::new(Permission::FullDiskAccess, status, false);
            assert_eq!((row.chip, row.action), (Chip::Off, Some(Action::OpenSettings)));
            // macOS lists an app here only once it is added with +, and
            // keeps an entry for the build it was added for.
            assert!(row.note.is_some_and(|note| note.starts_with("Dove not in the list?") && note.contains("remove it with −")));
        }
        let row = Row::new(Permission::FullDiskAccess, Status::Granted, false);
        assert_eq!((row.action, row.note), (None, None));
        let row = Row::new(Permission::DeveloperTools, Status::Unknown, false);
        assert_eq!((row.chip, row.action), (Chip::Unknown, Some(Action::OpenSettings)));
        assert!(row.note.is_some_and(|note| note.starts_with("Click + under the list")));
    }
}
