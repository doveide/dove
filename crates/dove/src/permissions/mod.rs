//! The macOS permissions dove's features need (Notifications, Microphone,
//! Full Disk Access, Developer Tools), where each stands, and the button
//! that asks for it: macOS's own prompt where it has one, else the pane of
//! System Settings where the user switches it on.
//!
//! [`Permissions`] is a global entity holding every listed permission's
//! status. It checks them at launch and again each time a dove window
//! becomes active (the user comes back from System Settings), and emits
//! [`PermissionsEvent::Changed`] when one changed. Off macOS nothing is
//! listed and nothing is checked.
//!
//! - [`model`]: the permissions, their statuses and what a row shows.
//! - `macos`: the checks and prompts.
//! - [`view`]: a permission's row, shared by the page and the first run.
//! - [`page`]: `Settings › Permissions`.

mod model;
mod page;
mod view;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

/// Off macOS nothing is listed, so nothing is ever checked or asked.
#[cfg(not(target_os = "macos"))]
mod platform {
    use super::model::{Permission, Status};

    pub fn bundle_id() -> Option<String> {
        None
    }

    pub async fn status(_: Permission) -> Status {
        Status::Unknown
    }

    pub async fn ask(_: Permission) {}
}

use std::collections::HashSet;

use gpui_kit::*;

pub use model::{Permission, Status};
pub use page::PermissionsPage;
pub use view::{Layout, row};

use model::{Action, Row};

pub enum PermissionsEvent {
    /// A permission's status changed.
    Changed,
}

struct GlobalPermissions(Entity<Permissions>);

impl Global for GlobalPermissions {}

pub struct Permissions {
    /// Every listed permission and its status, in the rows' order. Unknown
    /// until the first check answers.
    statuses: Vec<(Permission, Status)>,
    /// dove's bundle id, for the Notifications pane's entry.
    bundle_id: Option<String>,
    refreshing: Option<Task<()>>,
    /// macOS's prompt, while it is up.
    asking: Option<Task<()>>,
    /// The permissions whose button was clicked since launch.
    acted: HashSet<Permission>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PermissionsEvent> for Permissions {}

impl Permissions {
    /// Install the entity and start the first check.
    pub fn init(cx: &mut App) {
        let permissions = cx.new(|cx| {
            let mut permissions = Self {
                statuses: model::shown().into_iter().map(|permission| (permission, Status::Unknown)).collect(),
                bundle_id: platform::bundle_id(),
                refreshing: None,
                asking: None,
                acted: HashSet::new(),
                _subscriptions: Vec::new(),
            };
            permissions.refresh(cx);
            permissions
        });
        cx.set_global(GlobalPermissions(permissions));
    }

    pub fn global(cx: &App) -> Option<Entity<Permissions>> {
        cx.try_global::<GlobalPermissions>().map(|permissions| permissions.0.clone())
    }

    /// Check again each time `window` becomes active: the user may be back
    /// from System Settings.
    pub fn attach(window: &mut Window, cx: &mut App) {
        let Some(permissions) = Self::global(cx) else {
            return;
        };
        permissions.update(cx, |permissions, cx| {
            permissions._subscriptions.push(cx.observe_window_activation(window, |permissions, window, cx| {
                if window.is_window_active() {
                    permissions.refresh(cx);
                }
            }));
        });
    }

    /// Every listed permission and its status, in the rows' order.
    pub fn statuses(&self) -> &[(Permission, Status)] {
        &self.statuses
    }

    /// Whether the first run's Permissions step is answered
    /// ([`model::answered`]).
    pub fn answered(&self) -> bool {
        model::answered(&self.statuses, &self.acted)
    }

    fn status_of(&self, permission: Permission) -> Status {
        self.statuses
            .iter()
            .find(|(listed, _)| *listed == permission)
            .map_or(Status::Unknown, |(_, status)| *status)
    }

    /// Check every listed permission again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.statuses.is_empty() {
            return;
        }
        let permissions: Vec<Permission> = self.statuses.iter().map(|(permission, _)| *permission).collect();
        self.refreshing = Some(cx.spawn(async move |this, cx| {
            let mut statuses = Vec::with_capacity(permissions.len());
            for permission in permissions {
                statuses.push((permission, platform::status(permission).await));
            }
            let _ = this.update(cx, |this, cx| {
                if this.statuses != statuses {
                    this.statuses = statuses;
                    cx.emit(PermissionsEvent::Changed);
                    cx.notify();
                }
            });
        }));
    }

    /// [`Permissions::refresh`] on the global entity.
    pub fn refresh_global(cx: &mut App) {
        if let Some(permissions) = Self::global(cx) {
            permissions.update(cx, |permissions, cx| permissions.refresh(cx));
        }
    }

    /// Do what `permission`'s row button offers: macOS's prompt (then check
    /// again), or its pane of System Settings (checked again when the user
    /// comes back to dove).
    pub fn act(permission: Permission, cx: &mut App) {
        let Some(permissions) = Self::global(cx) else {
            return;
        };
        permissions.update(cx, |permissions, cx| {
            match Row::new(permission, permissions.status_of(permission)).action {
                Some(Action::Ask) => {
                    permissions.asking = Some(cx.spawn(async move |this, cx| {
                        platform::ask(permission).await;
                        let _ = this.update(cx, |this, cx| this.refresh(cx));
                    }));
                }
                Some(Action::OpenSettings) => {
                    crate::automation::open_url(&permission.settings_url(permissions.bundle_id.as_deref()), cx);
                }
                None => return,
            }
            if permissions.acted.insert(permission) {
                cx.notify();
            }
        });
    }
}

/// What settings search matches the Permissions page by: its listed
/// permissions' titles and reasons, lowercase.
pub fn haystack() -> String {
    model::shown()
        .into_iter()
        .map(|permission| format!("{} {}", permission.title(), permission.reason()).to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}
