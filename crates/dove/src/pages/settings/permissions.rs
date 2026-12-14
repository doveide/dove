//! Settings › Permissions (macOS only): what macOS lets Dove use, a row
//! each with its live status and one button ([`crate::system_permissions`]).
//! The rows turn on when the user comes back from System Settings.

use gpui_kit::assets::IconName;
use gpui_kit::*;

use crate::{
    settings::{
        registry::{Control, Def, Page, PageDef, Setting},
        store::RowCx,
    },
    system_permissions::{self, Permissions, model},
    theme::tokens,
};

pub const PAGE: PageDef = PageDef {
    id: Page::Permissions,
    title: "Permissions",
    subtitle: "What macOS lets Dove use. A row turns on as soon as you come back from System Settings.",
    icon: IconName::ShieldCheck,
    settings: SETTINGS,
};

/// The page shows on macOS only.
fn on_macos(_: &App) -> bool {
    dove_os::privacy::supported()
}

/// Values the page keeps but doesn't draw.
fn never_shown(_: &App) -> bool {
    false
}

/// A permission's row: `permissions.<key>`.
const fn permission(id: &'static str, section: &'static str, label: &'static str, words: &'static str) -> Setting {
    Setting::new(id, Page::Permissions, section, label, Def::Null, Control::Block(row)).words(words).when(on_macos)
}

const MEDIA: &str = model::SECTIONS[0].0;
const COMPUTER_USE: &str = model::SECTIONS[1].0;
const FILES: &str = model::SECTIONS[2].0;

pub const SETTINGS: &[Setting] = &[
    permission("permissions.notifications", MEDIA, "Notifications", "privacy alert banner allow system settings"),
    #[cfg(feature = "voice")]
    permission("permissions.microphone", MEDIA, "Microphone", "privacy voice push to talk dictation allow"),
    permission("permissions.accessibility", COMPUTER_USE, "Accessibility", "privacy computer use click type control mouse keyboard"),
    permission("permissions.screen_recording", COMPUTER_USE, "Screen Recording", "privacy computer use screenshot capture see windows"),
    permission("permissions.full_disk_access", FILES, "Full Disk Access", "privacy files folders documents desktop downloads"),
    permission("permissions.developer_tools", FILES, "Developer Tools", "privacy build run gatekeeper scan slow"),
    Setting::new(system_permissions::GRANTED, Page::Permissions, "", "", Def::Strs(&[]), Control::Note("")).when(never_shown),
];

/// `permissions.<key>`'s row.
fn row(row: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let permission = row.setting.id.strip_prefix("permissions.").and_then(model::from_key);
    match (permission, Permissions::global(cx)) {
        (Some(permission), Some(permissions)) => system_permissions::view::row(permission, permissions.read(cx), &t),
        _ => div().into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    /// The permissions' rows are all declared, in their sections' order.
    #[test]
    fn every_permission_has_its_row() {
        let blocks = || SETTINGS.iter().filter(|setting| matches!(setting.control, Control::Block(_)));
        let ids: Vec<&str> = blocks().map(|setting| setting.id).collect();
        let rows: Vec<String> = model::SECTIONS
            .iter()
            .flat_map(|(_, permissions)| permissions.iter())
            .map(|permission| format!("permissions.{}", model::key(*permission)))
            .collect();
        assert_eq!(ids, rows);
        for setting in blocks() {
            let permission = model::from_key(setting.id.strip_prefix("permissions.").unwrap()).unwrap();
            assert_eq!(setting.label, model::title(permission));
            assert_eq!(setting.section, model::SECTIONS.iter().find(|(_, listed)| listed.contains(&permission)).unwrap().0);
        }
    }
}
