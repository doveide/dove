//! `org.freedesktop.Notifications` on the session bus. The daemon numbers
//! what it shows; the centre keeps which number is which notification, so a
//! newer one replaces it, `remove` closes it, and an `ActionInvoked` comes
//! back as the notification's launch or button argument.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use zbus::{
    blocking::{Connection, MessageIterator},
    message::Type as MessageType,
    zvariant::Value,
};

use super::{Activation, App, DEFAULT_ACTION, Notification, body_with_attribution, escape, freedesktop_actions};
use crate::{Error, Result};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

#[zbus::proxy(interface = "org.freedesktop.Notifications", default_service = "org.freedesktop.Notifications", default_path = "/org/freedesktop/Notifications")]
trait Notifications {
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    fn get_capabilities(&self) -> zbus::Result<Vec<String>>;
}

/// Whether a notification daemon answers (it may be started on demand, so
/// its name needn't be on the bus yet).
pub fn supported() -> bool {
    Connection::session()
        .ok()
        .and_then(|connection| NotificationsProxyBlocking::new(&connection).ok())
        .is_some_and(|proxy| proxy.get_capabilities().is_ok())
}

/// What the daemon shows of ours, both ways.
#[derive(Default)]
struct Shown {
    /// Our id → the daemon's number.
    numbers: HashMap<String, u32>,
    /// The daemon's number → our id and launch.
    ours: HashMap<u32, (String, String)>,
}

impl Shown {
    fn forget(&mut self, number: u32) {
        if let Some((id, _)) = self.ours.remove(&number) {
            self.numbers.remove(&id);
        }
    }
}

pub struct Centre {
    proxy: NotificationsProxyBlocking<'static>,
    app_name: String,
    icon: Option<PathBuf>,
    actions: bool,
    markup: bool,
    shown: Arc<Mutex<Shown>>,
}

impl Centre {
    pub fn new(app: App, on_activate: Box<dyn Fn(Activation) + Send + Sync>) -> Result<Self> {
        let connection = Connection::session().map_err(|_| Error::Unsupported("a D-Bus session bus"))?;
        let proxy = NotificationsProxyBlocking::new(&connection).map_err(dbus)?;
        let capabilities = proxy.get_capabilities().map_err(|_| Error::Unsupported("a notification daemon"))?;
        let has = |name: &str| capabilities.iter().any(|capability| capability == name);
        let shown = Arc::new(Mutex::new(Shown::default()));
        listen(connection, shown.clone(), on_activate)?;
        Ok(Centre { proxy, app_name: app.name.to_string(), icon: write_icon(&app), actions: has("actions"), markup: has("body-markup"), shown })
    }

    pub fn show(&self, notification: &Notification) -> Result<()> {
        let body = body_with_attribution(notification);
        let body = if self.markup { escape(&body) } else { body };
        let actions = if self.actions { freedesktop_actions(notification) } else { Vec::new() };
        let mut hints = HashMap::new();
        hints.insert("desktop-entry", Value::from(crate::badge::DESKTOP_ENTRY));
        let icon = self.icon.as_ref().map(|icon| icon.to_string_lossy().into_owned()).unwrap_or_default();
        let replaces = self.lock().numbers.get(&notification.id).copied().unwrap_or(0);
        let number = self.proxy.notify(&self.app_name, replaces, &icon, &notification.title, &body, &actions, hints, -1).map_err(dbus)?;
        let mut shown = self.lock();
        shown.forget(replaces);
        shown.numbers.insert(notification.id.clone(), number);
        shown.ours.insert(number, (notification.id.clone(), notification.launch.clone()));
        Ok(())
    }

    pub fn remove(&self, id: &str) {
        let Some(number) = self.lock().numbers.get(id).copied() else { return };
        self.lock().forget(number);
        if let Err(error) = self.proxy.close_notification(number) {
            log::debug!("closing a notification: {error}");
        }
    }

    pub fn supports_actions(&self) -> bool {
        self.actions
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shown> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn dbus(error: zbus::Error) -> Error {
    Error::Os(error.to_string())
}

/// The daemon's signals, on a thread of their own: a click hands back what
/// the notification carries, a close forgets it.
fn listen(connection: Connection, shown: Arc<Mutex<Shown>>, on_activate: Box<dyn Fn(Activation) + Send + Sync>) -> Result<()> {
    let rule = zbus::MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(SERVICE)
        .and_then(|rule| rule.path(PATH))
        .map_err(dbus)?
        .build();
    let messages = MessageIterator::for_match_rule(rule, &connection, Some(64)).map_err(dbus)?;
    std::thread::Builder::new().name("notifications".into()).spawn(move || {
        for message in messages.flatten() {
            let header = message.header();
            let member = header.member().map(|member| member.as_str().to_owned());
            let lock = || shown.lock().unwrap_or_else(PoisonError::into_inner);
            match member.as_deref() {
                Some("ActionInvoked") => {
                    let Ok((number, key)) = message.body().deserialize::<(u32, String)>() else { continue };
                    let Some((id, launch)) = lock().ours.get(&number).cloned() else { continue };
                    let argument = if key == DEFAULT_ACTION { launch } else { key };
                    on_activate(Activation { id, argument });
                }
                Some("NotificationClosed") => {
                    if let Ok((number, _reason)) = message.body().deserialize::<(u32, u32)>() {
                        lock().forget(number);
                    }
                }
                _ => {}
            }
        }
    })?;
    Ok(())
}

/// The app's icon as a file the daemon can read (in the user's runtime
/// folder), or none when it can't be written.
fn write_icon(app: &App) -> Option<PathBuf> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let path = folder.join(format!("{}-notification-icon.png", app.name.to_lowercase()));
    if std::fs::metadata(&path).map(|meta| meta.len()).ok() != Some(app.icon_png.len() as u64)
        && let Err(error) = std::fs::write(&path, app.icon_png)
    {
        log::debug!("writing the notification icon: {error}");
        return None;
    }
    Some(path)
}
