//! The macOS permissions Dove's features use (Notifications, Microphone,
//! Accessibility and Screen Recording for computer use, Full Disk Access,
//! Developer Tools), where each stands, and the button that asks for it:
//! macOS's own prompt where it has one, else the pane of System Settings
//! where the user switches it on ([`dove_os::privacy`]).
//!
//! [`Permissions`] is a global entity with every permission's status. It
//! checks them at launch and each time a Dove window becomes active (the
//! user comes back from System Settings), and notifies its observers when
//! one changed. Off macOS nothing is listed and nothing is checked.
//!
//! Each check stores the permissions that are on ([`GRANTED`]). One stored
//! on that the first check at launch finds off was turned off by macOS (it
//! does that when a new build is signed differently), and the first Dove
//! window says so ([`notice`]).
//!
//! - [`model`]: what a row says and offers.
//! - [`view`]: a permission's row, shared by Settings › Permissions and the
//!   first launch.
//! - [`notice`]: the toasts that point at a permission.

pub mod model;
mod notice;
pub mod view;

use std::collections::HashSet;

use dove_os::privacy::{self, Permission, Status};
use gpui_kit::*;
use serde_json::json;

#[cfg(feature = "voice")]
pub use notice::microphone_refused;

use crate::settings::store::{self, Scope};
use model::{Action, Row};

/// The settings key of the permissions last seen on, by [`model::key`].
pub const GRANTED: &str = "permissions.granted";

struct GlobalPermissions(Entity<Permissions>);

impl Global for GlobalPermissions {}

pub struct Permissions {
    /// Every listed permission and its status, in the rows' order. Unknown
    /// until the first check answers.
    statuses: Vec<(Permission, Status)>,
    /// Dove's bundle id, for the Notifications pane's entry.
    bundle_id: Option<String>,
    refreshing: Option<Task<()>>,
    /// macOS's prompt, while it is up.
    asking: Option<Task<()>>,
    /// The permissions whose button was clicked since launch.
    acted: HashSet<Permission>,
    /// Whether a check has answered since launch.
    checked: bool,
    /// What macOS turned off since Dove last saw it on, until there is a
    /// window to say so in.
    lost: Vec<(Permission, Status)>,
    /// The first Dove window, where the notice of `lost` shows.
    window: Option<AnyWindowHandle>,
    _subscriptions: Vec<Subscription>,
}

impl Permissions {
    /// Install the entity and start the first check.
    pub fn init(cx: &mut App) {
        let permissions = cx.new(|cx| {
            let statuses =
                if privacy::supported() { model::listed().map(|permission| (permission, Status::Unknown)).collect() } else { Vec::new() };
            let mut permissions = Self {
                statuses,
                bundle_id: privacy::bundle_id(),
                refreshing: None,
                asking: None,
                acted: HashSet::new(),
                checked: false,
                lost: Vec::new(),
                window: None,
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
    /// from System Settings. The first window attached shows the notice of
    /// what macOS turned off.
    pub fn attach(window: &mut Window, cx: &mut App) {
        let Some(permissions) = Self::global(cx) else {
            return;
        };
        permissions.update(cx, |permissions, cx| {
            if permissions.statuses.is_empty() {
                return;
            }
            permissions.window.get_or_insert(window.window_handle());
            if !permissions.lost.is_empty() {
                let lost = std::mem::take(&mut permissions.lost);
                window.defer(cx, move |window, cx| notice::lost(&lost, window, cx));
            }
            permissions._subscriptions.push(cx.observe_window_activation(window, |permissions, window, cx| {
                if window.is_window_active() {
                    permissions.refresh(cx);
                }
            }));
        });
    }

    /// `permission`'s status; unknown when it isn't listed.
    pub fn status(&self, permission: Permission) -> Status {
        self.statuses.iter().find(|(listed, _)| *listed == permission).map_or(Status::Unknown, |(_, status)| *status)
    }

    /// What `permission`'s row shows now.
    pub fn row(&self, permission: Permission) -> Row {
        Row::new(permission, self.status(permission), self.acted.contains(&permission))
    }

    /// Whether the first launch's Permissions step is answered
    /// ([`model::answered`]).
    pub fn answered(&self) -> bool {
        model::answered(&self.statuses, &self.acted)
    }

    /// Check every listed permission again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.statuses.is_empty() {
            return;
        }
        let permissions: Vec<Permission> = self.statuses.iter().map(|(permission, _)| *permission).collect();
        self.refreshing = Some(cx.spawn(async move |this, cx| {
            let statuses = cx
                .background_executor()
                .spawn(
                    async move { permissions.into_iter().map(|permission| (permission, privacy::status(permission))).collect::<Vec<_>>() },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                let first = !std::mem::replace(&mut this.checked, true);
                if first || this.statuses != statuses {
                    let lost = remember_granted(&statuses, cx);
                    if first && !lost.is_empty() {
                        this.lost = lost;
                        this.show_lost(cx);
                    }
                }
                if this.statuses != statuses {
                    this.statuses = statuses;
                    cx.notify();
                }
            });
        }));
    }

    /// Say what macOS turned off in the first Dove window, once there is
    /// one ([`Permissions::attach`] says it otherwise).
    fn show_lost(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.window else {
            return;
        };
        let lost = std::mem::take(&mut self.lost);
        let _ = cx.update_window(handle, |_, window, cx| notice::lost(&lost, window, cx));
    }

    /// [`Permissions::refresh`] on the global entity.
    pub fn refresh_global(cx: &mut App) {
        if let Some(permissions) = Self::global(cx) {
            permissions.update(cx, |permissions, cx| permissions.refresh(cx));
        }
    }

    /// Do what `permission`'s row button offers now; nothing once it is on.
    pub fn act(permission: Permission, cx: &mut App) {
        let Some(permissions) = Self::global(cx) else {
            return;
        };
        if let Some(action) = permissions.read(cx).row(permission).action {
            Self::perform(permission, action, cx);
        }
    }

    /// Do `action` for `permission`: macOS's prompt (then check again), or
    /// its pane of System Settings (checked again when the user comes back
    /// to Dove).
    pub fn perform(permission: Permission, action: Action, cx: &mut App) {
        let Some(permissions) = Self::global(cx) else {
            return;
        };
        permissions.update(cx, |permissions, cx| {
            match action {
                Action::Ask => {
                    let (sender, answered) = smol::channel::bounded::<()>(1);
                    privacy::ask(permission, move || {
                        let _ = sender.try_send(());
                    });
                    permissions.asking = Some(cx.spawn(async move |this, cx| {
                        let _ = answered.recv().await;
                        let _ = this.update(cx, |this, cx| this.refresh(cx));
                    }));
                }
                Action::OpenSettings => cx.open_url(&permission.settings_url(permissions.bundle_id.as_deref())),
            }
            permissions.acted.insert(permission);
            cx.notify();
        });
    }
}

/// Store which permissions are on now ([`model::compare_granted`]), and
/// return those macOS turned off since Dove last saw them on.
fn remember_granted(statuses: &[(Permission, Status)], cx: &mut App) -> Vec<(Permission, Status)> {
    let stored: Vec<String> = store::get(GRANTED, None);
    let (granted, lost) = model::compare_granted(&stored, statuses);
    if granted != stored {
        store::set(GRANTED, &Scope::User, Some(json!(granted)), cx);
    }
    lost
}
