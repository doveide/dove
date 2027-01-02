//! The privacy permissions a Mac asks the user for on an app's behalf
//! (System Settings › Privacy & Security, and Notifications): where each
//! stands for dove, the system's own prompt for those that have one, and the
//! pane of System Settings where each is switched on. Other OSes don't ask:
//! [`supported`] is false there and every status is [`Status::Unknown`].

#[cfg(target_os = "macos")]
#[path = "privacy/macos.rs"]
mod imp;
#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{Permission, Status};

    pub fn status(_: Permission) -> Status {
        Status::Unknown
    }

    pub fn ask(_: Permission, done: Box<dyn FnOnce() + Send>) {
        done();
    }

    pub fn bundle_id() -> Option<String> {
        None
    }
}

/// A permission a feature of dove needs from the OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Permission {
    Notifications,
    Microphone,
    Accessibility,
    ScreenRecording,
    FullDiskAccess,
    DeveloperTools,
}

impl Permission {
    pub const ALL: [Permission; 6] = [
        Permission::Notifications,
        Permission::Microphone,
        Permission::Accessibility,
        Permission::ScreenRecording,
        Permission::FullDiskAccess,
        Permission::DeveloperTools,
    ];

    /// Whether the OS has a prompt for it ([`ask`]); the others are only
    /// switched on in System Settings.
    pub fn has_prompt(self) -> bool {
        !matches!(self, Permission::FullDiskAccess | Permission::DeveloperTools)
    }

    /// Whether the OS tells apps where it stands: never for Developer Tools.
    pub fn reported(self) -> bool {
        self != Permission::DeveloperTools
    }

    /// Whether a running app can tell "never asked" from "refused": the
    /// Accessibility and Screen Recording checks answer only yes or no.
    pub fn tells_refused(self) -> bool {
        matches!(self, Permission::Notifications | Permission::Microphone)
    }

    /// The pane of System Settings where it is switched on. Notifications
    /// open on the app's own entry when its bundle id is known (`bundle`).
    pub fn settings_url(self, bundle: Option<&str>) -> String {
        const PRIVACY: &str = "x-apple.systempreferences:com.apple.preference.security";
        const NOTIFICATIONS: &str = "x-apple.systempreferences:com.apple.Notifications-Settings.extension";
        let anchor = match self {
            Permission::Notifications => {
                return match bundle {
                    Some(id) => format!("{NOTIFICATIONS}?id={id}"),
                    None => NOTIFICATIONS.to_string(),
                };
            }
            Permission::Microphone => "Privacy_Microphone",
            Permission::Accessibility => "Privacy_Accessibility",
            Permission::ScreenRecording => "Privacy_ScreenCapture",
            Permission::FullDiskAccess => "Privacy_AllFiles",
            Permission::DeveloperTools => "Privacy_DevTools",
        };
        format!("{PRIVACY}?{anchor}")
    }
}

/// Where a permission stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Granted,
    /// Never asked for; for a permission that can't tell
    /// ([`Permission::tells_refused`]), also refused or switched off.
    NotAsked,
    Denied,
    /// The OS doesn't say, or the check couldn't run (outside an app
    /// bundle, another OS).
    Unknown,
}

/// Whether this OS has privacy permissions to ask for (macOS).
pub fn supported() -> bool {
    cfg!(target_os = "macos")
}

/// Where `permission` stands now. May wait briefly for the system's answer
/// (notifications), so call it off the UI thread. Never prompts.
pub fn status(permission: Permission) -> Status {
    imp::status(permission)
}

/// Bring up the system's prompt for `permission`; `done` runs (on any
/// thread) once it is answered, or at once when there is no prompt to wait
/// for. The Accessibility and Screen Recording prompts point at System
/// Settings and aren't waited for; when not granted, dove's entry for them
/// is cleared first, as one left by a build signed differently looks
/// switched on but refuses this one. So call it only on the user's click.
pub fn ask(permission: Permission, done: impl FnOnce() + Send + 'static) {
    imp::ask(permission, Box::new(done));
}

/// The app's bundle id (`io.github.doveide.dove`, the dev bundle's
/// `io.github.doveide.dove.dev`); none outside an app bundle.
pub fn bundle_id() -> Option<String> {
    imp::bundle_id()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_permission_opens_its_own_pane() {
        assert_eq!(
            Permission::Notifications.settings_url(Some("io.github.doveide.dove.dev")),
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=io.github.doveide.dove.dev"
        );
        assert_eq!(Permission::Notifications.settings_url(None), "x-apple.systempreferences:com.apple.Notifications-Settings.extension");
        let anchors = [
            (Permission::Microphone, "Privacy_Microphone"),
            (Permission::Accessibility, "Privacy_Accessibility"),
            (Permission::ScreenRecording, "Privacy_ScreenCapture"),
            (Permission::FullDiskAccess, "Privacy_AllFiles"),
            (Permission::DeveloperTools, "Privacy_DevTools"),
        ];
        for (permission, anchor) in anchors {
            assert_eq!(
                permission.settings_url(Some("io.github.doveide.dove")),
                format!("x-apple.systempreferences:com.apple.preference.security?{anchor}")
            );
        }
    }

    /// Tests run outside an app bundle: nothing may touch the notification
    /// centre there (it aborts the process), so the answer is Unknown.
    #[test]
    fn outside_a_bundle_notifications_are_unknown_and_nothing_aborts() {
        assert_eq!(bundle_id(), None);
        assert_eq!(status(Permission::Notifications), Status::Unknown);
        let (sender, answered) = std::sync::mpsc::channel();
        ask(Permission::Notifications, move || sender.send(()).unwrap());
        answered.recv_timeout(std::time::Duration::from_secs(1)).expect("done runs without a prompt");
        assert_eq!(status(Permission::DeveloperTools), Status::Unknown);
    }
}
