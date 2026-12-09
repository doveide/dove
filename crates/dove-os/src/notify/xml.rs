//! A WinRT toast's XML (Windows; built in every test).

use super::{Notification, escape};

/// `notification` as a `ToastGeneric` toast: title, body, attribution, and
/// its buttons, every activation in the foreground.
pub fn toast(notification: &Notification) -> String {
    let mut out = format!(
        r#"<toast launch="{}" activationType="foreground"><visual><binding template="ToastGeneric">"#,
        escape(&notification.launch)
    );
    out.push_str(&format!("<text>{}</text>", escape(&notification.title)));
    if !notification.body.is_empty() {
        out.push_str(&format!("<text>{}</text>", escape(&notification.body)));
    }
    if let Some(attribution) = &notification.attribution {
        out.push_str(&format!(r#"<text placement="attribution">{}</text>"#, escape(attribution)));
    }
    out.push_str("</binding></visual>");
    if !notification.actions.is_empty() {
        out.push_str("<actions>");
        for action in &notification.actions {
            out.push_str(&format!(
                r#"<action content="{}" arguments="{}" activationType="foreground"/>"#,
                escape(&action.label),
                escape(&action.argument)
            ));
        }
        out.push_str("</actions>");
    }
    out.push_str("</toast>");
    out
}
