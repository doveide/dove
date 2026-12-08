//! The macOS permissions dove lists, what each row says and offers, as
//! plain data (no GPUI and no system calls here, so it is tested on every
//! OS).

use std::collections::HashSet;

/// A system permission a feature of dove needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Permission {
    Notifications,
    Microphone,
    FullDiskAccess,
    DeveloperTools,
    Accessibility,
    ScreenRecording,
}

/// Where System Settings' Privacy & Security panes are; a pane's anchor
/// follows the `?`.
const PRIVACY_PANE: &str = "x-apple.systempreferences:com.apple.preference.security";
const NOTIFICATIONS_PANE: &str = "x-apple.systempreferences:com.apple.preference.notifications";

impl Permission {
    /// Every permission, in the order the rows are listed.
    pub const ALL: [Permission; 6] = [
        Permission::Notifications,
        Permission::Microphone,
        Permission::FullDiskAccess,
        Permission::DeveloperTools,
        Permission::Accessibility,
        Permission::ScreenRecording,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Permission::Notifications => "Notifications",
            Permission::Microphone => "Microphone",
            Permission::FullDiskAccess => "Full Disk Access",
            Permission::DeveloperTools => "Developer Tools",
            Permission::Accessibility => "Accessibility",
            Permission::ScreenRecording => "Screen Recording",
        }
    }

    /// What dove does with it, as the row says it.
    pub fn reason(self) -> &'static str {
        match self {
            Permission::Notifications => "Hear when an agent finishes or needs you.",
            Permission::Microphone => "Talk to dove with push-to-talk.",
            Permission::FullDiskAccess => {
                "Agents and the terminal can work in Documents, Desktop, Downloads and other apps' data without a \
                 prompt each time."
            }
            Permission::DeveloperTools => {
                "Programs you build and run from dove start without macOS's security scan slowing them down."
            }
            Permission::Accessibility | Permission::ScreenRecording => "Let agents use your Mac.",
        }
    }

    /// Whether macOS shows its own prompt for it. The others are switched
    /// on by hand in System Settings.
    pub fn promptable(self) -> bool {
        matches!(self, Permission::Notifications | Permission::Microphone)
    }

    /// Whether dove works fine without it (the row says "Optional").
    pub fn optional(self) -> bool {
        matches!(self, Permission::FullDiskAccess | Permission::DeveloperTools)
    }

    /// Whether it applies only once dove restarts.
    pub fn needs_restart(self) -> bool {
        self == Permission::ScreenRecording
    }

    /// Whether macOS tells an app if it has it. Developer Tools it never
    /// does, so its status is always [`Status::Unknown`].
    pub fn reported(self) -> bool {
        self != Permission::DeveloperTools
    }

    /// Whether this dove lists it, on macOS (`macos`) or elsewhere: nothing
    /// is listed off macOS.
    pub fn shown_on(self, macos: bool) -> bool {
        macos
            && match self {
                Permission::Accessibility | Permission::ScreenRecording => computer_use(),
                _ => true,
            }
    }

    /// Whether this dove lists it.
    pub fn shown(self) -> bool {
        self.shown_on(cfg!(target_os = "macos"))
    }

    /// The System Settings pane where it is switched on. Notifications
    /// open on dove's own entry when the bundle id is known (the dev
    /// bundle's differs from a release's).
    pub fn settings_url(self, bundle_id: Option<&str>) -> String {
        let anchor = match self {
            Permission::Notifications => {
                return match bundle_id {
                    Some(id) => format!("{NOTIFICATIONS_PANE}?id={id}"),
                    None => NOTIFICATIONS_PANE.to_string(),
                };
            }
            Permission::Microphone => "Privacy_Microphone",
            Permission::FullDiskAccess => "Privacy_AllFiles",
            Permission::DeveloperTools => "Privacy_DevTools",
            Permission::Accessibility => "Privacy_Accessibility",
            Permission::ScreenRecording => "Privacy_ScreenCapture",
        };
        format!("{PRIVACY_PANE}?{anchor}")
    }
}

/// Whether computer use's permissions (Accessibility, Screen Recording)
/// are listed: not until computer use on macOS lands (#44).
fn computer_use() -> bool {
    false
}

/// The permissions this dove lists, in order.
pub fn shown() -> Vec<Permission> {
    Permission::ALL.into_iter().filter(|permission| permission.shown()).collect()
}

/// Where a permission stands, as macOS reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Granted,
    /// Never asked for, or (for a permission macOS has no prompt for) not
    /// switched on: macOS doesn't tell those apart.
    NotAsked,
    Denied,
    /// macOS doesn't say, or dove couldn't check.
    Unknown,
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
            Chip::On => "On ✓",
            Chip::Off => "Off",
            Chip::NotAsked => "Not asked",
            Chip::Unknown => "macOS doesn't say",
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

/// What a permission's row shows for a status: its chip, its button (none
/// once granted) and a note under the reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub chip: Chip,
    pub action: Option<Action>,
    pub note: Option<&'static str>,
}

impl Row {
    pub fn new(permission: Permission, status: Status) -> Self {
        let (chip, action) = match status {
            Status::Granted => (Chip::On, None),
            Status::NotAsked if permission.promptable() => (Chip::NotAsked, Some(Action::Ask)),
            Status::NotAsked | Status::Denied => (Chip::Off, Some(Action::OpenSettings)),
            Status::Unknown => (Chip::Unknown, Some(Action::OpenSettings)),
        };
        let note = if !permission.reported() {
            Some("macOS doesn't tell apps whether this one is on.")
        } else if status == Status::Granted && permission.needs_restart() {
            Some("Takes effect after dove restarts.")
        } else {
            None
        };
        Self { chip, action, note }
    }
}

/// Whether the first run's Permissions step is answered: every listed
/// permission dove needs (not the optional ones) is on, or every row is on
/// or had its button clicked (`acted`). Never with nothing listed.
pub fn answered(statuses: &[(Permission, Status)], acted: &HashSet<Permission>) -> bool {
    let granted = |status: Status| status == Status::Granted;
    !statuses.is_empty()
        && (statuses.iter().all(|(permission, status)| permission.optional() || granted(*status))
            || statuses.iter().all(|(permission, status)| granted(*status) || acted.contains(permission)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_run_step_is_answered_once_each_row_is_on_or_clicked() {
        let listed = |statuses: [Status; 4]| -> Vec<(Permission, Status)> {
            [Permission::Notifications, Permission::Microphone, Permission::FullDiskAccess, Permission::DeveloperTools]
                .into_iter()
                .zip(statuses)
                .collect()
        };
        let none = HashSet::new();
        // Nothing listed (off macOS): never answered.
        assert!(!answered(&[], &none));
        // The two dove needs are on; the optional ones don't count.
        let needed_on = listed([Status::Granted, Status::Granted, Status::NotAsked, Status::Unknown]);
        assert!(answered(&needed_on, &none));
        let mic_off = listed([Status::Granted, Status::Denied, Status::NotAsked, Status::Unknown]);
        assert!(!answered(&mic_off, &none));
        // Or every row without a check had its button clicked.
        let some = HashSet::from([Permission::Microphone, Permission::FullDiskAccess]);
        assert!(!answered(&mic_off, &some));
        let all = HashSet::from([Permission::Microphone, Permission::FullDiskAccess, Permission::DeveloperTools]);
        assert!(answered(&mic_off, &all));
    }

    #[test]
    fn a_promptable_permission_asks_until_macos_has_an_answer() {
        let row = Row::new(Permission::Microphone, Status::NotAsked);
        assert_eq!((row.chip, row.action), (Chip::NotAsked, Some(Action::Ask)));
        let row = Row::new(Permission::Microphone, Status::Denied);
        assert_eq!((row.chip, row.action), (Chip::Off, Some(Action::OpenSettings)));
        let row = Row::new(Permission::Notifications, Status::Granted);
        assert_eq!(row, Row { chip: Chip::On, action: None, note: None });
    }

    #[test]
    fn a_permission_without_a_prompt_only_opens_settings() {
        for status in [Status::NotAsked, Status::Denied] {
            let row = Row::new(Permission::FullDiskAccess, status);
            assert_eq!((row.chip, row.action), (Chip::Off, Some(Action::OpenSettings)));
        }
        let row = Row::new(Permission::FullDiskAccess, Status::Granted);
        assert_eq!((row.chip, row.action), (Chip::On, None));
    }

    #[test]
    fn developer_tools_says_macos_doesnt_report_it() {
        let row = Row::new(Permission::DeveloperTools, Status::Unknown);
        assert_eq!((row.chip, row.action), (Chip::Unknown, Some(Action::OpenSettings)));
        assert!(row.note.is_some());
        assert!(!Permission::DeveloperTools.reported());
        assert!(Permission::DeveloperTools.optional());
    }

    #[test]
    fn screen_recording_says_it_needs_a_restart_once_granted() {
        assert_eq!(Row::new(Permission::ScreenRecording, Status::Granted).note, Some("Takes effect after dove restarts."));
        assert_eq!(Row::new(Permission::ScreenRecording, Status::Denied).note, None);
        assert!(Permission::ALL.iter().filter(|permission| permission.needs_restart()).eq([&Permission::ScreenRecording]));
    }

    #[test]
    fn macos_lists_all_but_computer_use_and_nothing_elsewhere() {
        let on_macos: Vec<Permission> = Permission::ALL.into_iter().filter(|permission| permission.shown_on(true)).collect();
        assert_eq!(
            on_macos,
            [Permission::Notifications, Permission::Microphone, Permission::FullDiskAccess, Permission::DeveloperTools]
        );
        assert!(Permission::ALL.iter().all(|permission| !permission.shown_on(false)));
        assert_eq!(shown().is_empty(), !cfg!(target_os = "macos"));
    }

    #[test]
    fn each_permission_opens_its_own_pane() {
        assert_eq!(
            Permission::Notifications.settings_url(Some("io.github.doveide.dove.dev")),
            "x-apple.systempreferences:com.apple.preference.notifications?id=io.github.doveide.dove.dev"
        );
        assert_eq!(
            Permission::Notifications.settings_url(None),
            "x-apple.systempreferences:com.apple.preference.notifications"
        );
        let anchors = [
            (Permission::Microphone, "Privacy_Microphone"),
            (Permission::FullDiskAccess, "Privacy_AllFiles"),
            (Permission::DeveloperTools, "Privacy_DevTools"),
            (Permission::Accessibility, "Privacy_Accessibility"),
            (Permission::ScreenRecording, "Privacy_ScreenCapture"),
        ];
        for (permission, anchor) in anchors {
            assert_eq!(
                permission.settings_url(Some("io.github.doveide.dove")),
                format!("x-apple.systempreferences:com.apple.preference.security?{anchor}")
            );
        }
    }
}
