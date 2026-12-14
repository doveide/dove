//! Toasts that point at a permission: push-to-talk was refused the
//! microphone, and the notice at launch that macOS turned off a permission
//! Dove had.

use dove_os::privacy::{Permission, Status};
use gpui_kit::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    notification::{Notification, NotificationType},
};
use gpui_kit::*;

use super::{
    Permissions,
    model::{self, Action, Row},
};

/// The microphone toast's kind: shown again, it replaces the one up.
#[cfg(feature = "voice")]
struct MicrophoneRefused;

/// The launch notice's kind.
struct Lost;

/// Push-to-talk failed with `message`: when macOS refuses Dove the
/// microphone, the toast says so with Open Settings on its pane. Returns
/// whether it showed (else the caller says `message` its own way).
#[cfg(feature = "voice")]
pub fn microphone_refused(message: SharedString, window: &mut Window, cx: &mut App) -> bool {
    if dove_os::privacy::status(Permission::Microphone) != Status::Denied {
        return false;
    }
    let notification = Notification::new().id::<MicrophoneRefused>().with_type(NotificationType::Error).message(message).autohide(false);
    push(notification, vec![(Permission::Microphone, Action::OpenSettings)], window, cx);
    true
}

/// macOS turned off `lost` (each with its status now), which Dove had on.
pub(super) fn lost(lost: &[(Permission, Status)], window: &mut Window, cx: &mut App) {
    let permissions: Vec<Permission> = lost.iter().map(|(permission, _)| *permission).collect();
    let (title, message) = model::lost_notice(&permissions);
    let buttons = lost.iter().filter_map(|&(permission, status)| Some((permission, Row::new(permission, status, false).action?))).collect();
    let notification = Notification::new().id::<Lost>().with_type(NotificationType::Warning).title(title).message(message).autohide(false);
    push(notification, buttons, window, cx);
}

/// Push `notification` with a button per `(permission, action)` that does
/// it ([`Permissions::perform`]) and dismisses the toast: named after the
/// action when there is one button, after the permission when there are
/// several.
fn push(notification: Notification, buttons: Vec<(Permission, Action)>, window: &mut Window, cx: &mut App) {
    let several = buttons.len() > 1;
    let notification = notification.content(move |_, _, cx| {
        let mut row = h_flex().mt(px(8.)).gap(px(8.));
        for (ix, &(permission, action)) in buttons.iter().enumerate() {
            let label = if several { model::title(permission) } else { action.label() };
            row = row.child(Button::new(("permission-notice", ix)).primary().small().label(label).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    Permissions::perform(permission, action, cx);
                    this.dismiss(window, cx);
                },
            )));
        }
        row.into_any_element()
    });
    window.push_notification(notification, cx);
}
