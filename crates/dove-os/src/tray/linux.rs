//! A StatusNotifierItem (ksni on zbus, the same async-io executor zbus runs
//! everywhere else in the app). Its icon is the PNG written where the host
//! finds it through the item's icon theme path.

use std::{
    path::PathBuf,
    sync::{Arc, LazyLock},
};

use ksni::{
    MenuItem, ToolTip,
    blocking::{Handle, TrayMethods as _},
    menu::StandardItem,
};

use super::{Event, Menu};
use crate::{Error, Result};

/// The icon's name in its theme path.
const ICON_NAME: &str = "dove-tray";

/// Whether a StatusNotifierWatcher (the tray's host) is on the session bus;
/// asked once.
pub fn supported() -> bool {
    static SUPPORTED: LazyLock<bool> = LazyLock::new(|| {
        let Ok(connection) = zbus::blocking::Connection::session() else { return false };
        let Ok(bus) = zbus::blocking::fdo::DBusProxy::new(&connection) else { return false };
        let Ok(name) = zbus::names::BusName::try_from("org.kde.StatusNotifierWatcher") else { return false };
        bus.name_has_owner(name).unwrap_or(false)
    });
    *SUPPORTED
}

struct Item {
    tooltip: String,
    menu: Menu,
    icon_folder: Option<PathBuf>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        crate::badge::DESKTOP_ENTRY.into()
    }

    fn title(&self) -> String {
        self.tooltip.clone()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        (self.on_event)(Event::Open);
    }

    fn icon_theme_path(&self) -> String {
        self.icon_folder.as_ref().map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn icon_name(&self) -> String {
        if self.icon_folder.is_some() { ICON_NAME.into() } else { crate::badge::DESKTOP_ENTRY.into() }
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: self.tooltip.clone(), ..ToolTip::default() }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut out: Vec<MenuItem<Self>> = self
            .menu
            .lines
            .iter()
            .map(|line| StandardItem { label: line.replace('_', "__"), enabled: false, ..StandardItem::default() }.into())
            .collect();
        if !out.is_empty() {
            out.push(MenuItem::Separator);
        }
        for (ix, label) in self.menu.items.iter().enumerate() {
            let on_event = self.on_event.clone();
            out.push(
                StandardItem {
                    label: label.replace('_', "__"),
                    activate: Box::new(move |_: &mut Self| on_event(Event::Item(ix))),
                    ..StandardItem::default()
                }
                .into(),
            );
        }
        out
    }
}

pub struct Tray {
    handle: Handle<Item>,
}

impl Tray {
    pub fn new(icon_png: &'static [u8], tooltip: &str, menu: &Menu, on_event: Box<dyn Fn(Event) + Send + Sync>) -> Result<Self> {
        let item = Item { tooltip: tooltip.into(), menu: menu.clone(), icon_folder: write_icon(icon_png), on_event: on_event.into() };
        let handle = item.spawn().map_err(|error| match error {
            ksni::Error::Watcher(_) | ksni::Error::WontShow => Error::Unsupported("a tray (no StatusNotifierWatcher on the session bus)"),
            error => Error::Os(error.to_string()),
        })?;
        Ok(Tray { handle })
    }

    pub fn update(&mut self, tooltip: &str, menu: &Menu) -> Result<()> {
        self.handle
            .update(|item| {
                item.tooltip = tooltip.into();
                item.menu = menu.clone();
            })
            .ok_or_else(|| Error::Os("the tray's service stopped".into()))
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // Its awaiter isn't waited on: the service ends on its own thread.
        let _ = self.handle.shutdown();
    }
}

/// The icon as `<folder only the user can open>/dove-tray/dove-tray.png`,
/// the folder being the item's icon theme path; none when it can't be
/// written (the host then looks the app's own icon up by name).
fn write_icon(png: &[u8]) -> Option<PathBuf> {
    crate::icon_file::dir()
        .and_then(|folder| crate::icon_file::own_dir(&folder.join(ICON_NAME)))
        .and_then(|folder| crate::icon_file::write(&folder, &format!("{ICON_NAME}.png"), png).map(|_| folder))
        .inspect_err(|error| log::debug!("writing the tray icon: {error}"))
        .ok()
}
