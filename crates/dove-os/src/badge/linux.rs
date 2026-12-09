//! Unity's `com.canonical.Unity.LauncherEntry.Update` signal: the app's
//! desktop entry and its count, which the docks that know it show on the
//! app's icon (one per app).

use std::{collections::HashMap, sync::LazyLock};

use raw_window_handle::RawWindowHandle;
use zbus::{blocking::Connection, zvariant::Value};

use super::DESKTOP_ENTRY;
use crate::{Error, Result};

/// The session bus, once; none without one.
static BUS: LazyLock<Option<Connection>> = LazyLock::new(|| Connection::session().ok());

pub fn supported() -> bool {
    BUS.is_some()
}

pub fn set_count(_window: RawWindowHandle, count: usize, _description: &str) -> Result<()> {
    let bus = BUS.as_ref().ok_or(Error::Unsupported("a D-Bus session bus"))?;
    let app = format!("application://{DESKTOP_ENTRY}.desktop");
    let mut properties: HashMap<&str, Value<'_>> = HashMap::new();
    properties.insert("count", Value::from(i64::try_from(count).unwrap_or(i64::MAX)));
    properties.insert("count-visible", Value::from(count > 0));
    bus.emit_signal(
        None::<zbus::names::BusName<'_>>,
        launcher_path(&app).as_str(),
        "com.canonical.Unity.LauncherEntry",
        "Update",
        &(app.as_str(), properties),
    )
    .map_err(|error| Error::Os(error.to_string()))
}

/// The object path the signal comes from: any valid path will do; this one
/// is the app's, as libunity makes it.
fn launcher_path(app: &str) -> String {
    let hash = app.bytes().fold(5381_u32, |hash, byte| hash.wrapping_mul(33).wrapping_add(u32::from(byte)));
    format!("/com/canonical/unity/launcherentry/{hash}")
}
