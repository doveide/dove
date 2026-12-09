//! The OS's own notifications, with buttons and their answers coming back.
//!
//! - Windows: WinRT toasts under the app's own id. An unpackaged app's id is
//!   registered for the user under `HKCU\Software\Classes\AppUserModelId`
//!   (name and icon), which is what Windows needs to show its toasts.
//! - macOS: the User Notifications framework. It serves only an app bundle:
//!   outside one (a bare `cargo run`) [`supported`] is false and
//!   [`Centre::new`] says so.
//! - Linux: `org.freedesktop.Notifications` on the session bus, the buttons
//!   as its actions and their clicks coming back as `ActionInvoked`.
//!
//! A click arrives on an OS thread (the UI thread on Windows and macOS, a
//! D-Bus thread on Linux) and is handed to the `on_activate` the centre was
//! made with.

use crate::Result;

#[cfg(any(windows, test))]
mod xml;

#[cfg(windows)]
#[path = "notify/windows.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "notify/macos.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "notify/linux.rs"]
mod imp;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod imp {
    use super::{Activation, App, Notification};
    use crate::{Error, Result};

    pub struct Centre;

    pub fn supported() -> bool {
        false
    }

    impl Centre {
        pub fn new(_: App, _: Box<dyn Fn(Activation) + Send + Sync>) -> Result<Self> {
            Err(Error::Unsupported("system notifications on this OS"))
        }
        pub fn show(&self, _: &Notification) -> Result<()> {
            Ok(())
        }
        pub fn remove(&self, _: &str) {}
        pub fn supports_actions(&self) -> bool {
            false
        }
    }
}

/// Who posts: the app's id (Windows' AppUserModelId), its name and its
/// icon (a PNG).
#[derive(Clone, Copy, Debug)]
pub struct App {
    pub id: &'static str,
    pub name: &'static str,
    pub icon_png: &'static [u8],
}

/// One notification.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notification {
    /// A later notification with the same id replaces it;
    /// [`Centre::remove`] takes it away.
    pub id: String,
    pub title: String,
    pub body: String,
    /// Said small under the app's name (the project) where the OS has a
    /// place for it (Windows' attribution, macOS' subtitle), else under the
    /// body.
    pub attribution: Option<String>,
    /// What a click on the notification itself hands back.
    pub launch: String,
    /// Its buttons, where the OS shows them ([`Centre::supports_actions`]).
    pub actions: Vec<Action>,
}

/// A button on a notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub label: String,
    /// What a click on it hands back.
    pub argument: String,
}

/// A click on a notification (its [`Notification::launch`]) or on one of
/// its buttons (that [`Action::argument`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activation {
    /// The notification's [`Notification::id`].
    pub id: String,
    pub argument: String,
}

/// Whether this OS session can show the app's notifications at all (macOS:
/// only from an app bundle).
pub fn supported() -> bool {
    imp::supported()
}

/// What shows these notifications, as a sentence names it: "Also shown by
/// Windows", "macOS won't show any", "from your desktop".
pub const SYSTEM_NAME: &str = if cfg!(windows) {
    "Windows"
} else if cfg!(target_os = "macos") {
    "macOS"
} else {
    "your desktop"
};

/// The same as a heading or a column's title: "Windows", "macOS",
/// "Desktop".
pub const SYSTEM_TITLE: &str = if cfg!(windows) {
    "Windows"
} else if cfg!(target_os = "macos") {
    "macOS"
} else {
    "Desktop"
};

/// These notifications as a heading: "Windows notifications", "macOS
/// notifications", "Desktop notifications".
pub const NOTIFICATIONS_TITLE: &str = if cfg!(windows) {
    "Windows notifications"
} else if cfg!(target_os = "macos") {
    "macOS notifications"
} else {
    "Desktop notifications"
};

/// The OS's notification centre, for one app. Its notifications stay
/// clickable for as long as it lives.
pub struct Centre(imp::Centre);

impl Centre {
    /// Register `app` with the OS (where it needs that) and take the clicks
    /// with `on_activate`. `Err(Unsupported)` where the OS can't show the
    /// app's notifications (macOS outside a bundle, no notification daemon).
    pub fn new(app: App, on_activate: impl Fn(Activation) + Send + Sync + 'static) -> Result<Self> {
        imp::Centre::new(app, Box::new(on_activate)).map(Centre)
    }

    /// Show `notification`, replacing one shown with the same id.
    pub fn show(&self, notification: &Notification) -> Result<()> {
        self.0.show(notification)
    }

    /// Take notification `id` off the OS's list (its request was answered).
    pub fn remove(&self, id: &str) {
        self.0.remove(id);
    }

    /// Whether the buttons show (a Linux daemon may not do actions).
    pub fn supports_actions(&self) -> bool {
        self.0.supports_actions()
    }

    /// Whether the OS shows the app's notifications: false once macOS has
    /// them turned off for it (the first prompt refused, or System
    /// Settings). Elsewhere the OS has no such switch for the app to read.
    pub fn allowed(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.0.allowed();
        #[cfg(not(target_os = "macos"))]
        true
    }
}

/// `text` with the five XML specials escaped (Windows' toast XML, a Linux
/// daemon's body markup).
#[cfg(any(windows, target_os = "linux", test))]
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The body with the attribution under it, for an OS that has no place of
/// its own for it.
#[cfg(any(target_os = "linux", test))]
fn body_with_attribution(notification: &Notification) -> String {
    match (&notification.attribution, notification.body.is_empty()) {
        (Some(attribution), true) => attribution.clone(),
        (Some(attribution), false) => format!("{}\n{attribution}", notification.body),
        (None, _) => notification.body.clone(),
    }
}

/// The action list a freedesktop daemon takes: key, label, key, label...;
/// `default` (a click on the notification) first, with no label.
#[cfg(any(target_os = "linux", test))]
fn freedesktop_actions(notification: &Notification) -> Vec<&str> {
    let mut out = vec![DEFAULT_ACTION, ""];
    for action in &notification.actions {
        out.push(&action.argument);
        out.push(&action.label);
    }
    out
}

/// The freedesktop action key of a click on the notification itself.
#[cfg(any(target_os = "linux", test))]
const DEFAULT_ACTION: &str = "default";

#[cfg(test)]
mod tests {
    use super::*;

    fn permission() -> Notification {
        Notification {
            id: "4".into(),
            title: "Reviewer wants to run cargo test <a> & \"b\"".into(),
            body: "gutter debounce".into(),
            attribution: Some("dove".into()),
            launch: "open:4".into(),
            actions: vec![
                Action { label: "Allow once".into(), argument: "act:4:1".into() },
                Action { label: "Open Dove".into(), argument: "open:4".into() },
            ],
        }
    }

    #[test]
    fn a_toast_escapes_its_words_and_carries_its_buttons() {
        let xml = xml::toast(&permission());
        assert!(xml.contains("cargo test &lt;a&gt; &amp; &quot;b&quot;"));
        assert!(xml.contains(r#"<action content="Allow once" arguments="act:4:1""#));
        assert!(xml.contains(r#"launch="open:4""#));
        assert!(xml.contains(r#"placement="attribution">dove<"#));
        let plain = xml::toast(&Notification { id: "5".into(), title: "Ready".into(), launch: "open:5".into(), ..Notification::default() });
        assert!(!plain.contains("<actions>") && !plain.contains("attribution"), "{plain}");
        assert_eq!(plain.matches("<text>").count(), 1, "no empty body line");
    }

    #[test]
    fn a_button_hands_back_its_argument_whatever_it_holds() {
        let mut notification = permission();
        notification.actions[0].argument = "all:1,3 & 'x'".into();
        let xml = xml::toast(&notification);
        let argument = xml.split(r#"<action content="Allow once" arguments=""#).nth(1).and_then(|rest| rest.split('"').next());
        assert_eq!(argument, Some("all:1,3 &amp; &apos;x&apos;"));
    }

    #[test]
    fn a_freedesktop_daemon_gets_the_click_then_each_button() {
        let notification = permission();
        assert_eq!(freedesktop_actions(&notification), ["default", "", "act:4:1", "Allow once", "open:4", "Open Dove"]);
        assert_eq!(body_with_attribution(&notification), "gutter debounce\ndove");
        let bare = Notification { attribution: Some("dove".into()), ..Notification::default() };
        assert_eq!(body_with_attribution(&bare), "dove");
        assert_eq!(escape("a<b>&'\""), "a&lt;b&gt;&amp;&apos;&quot;");
    }
}
