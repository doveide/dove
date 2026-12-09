//! `org.freedesktop.Notifications` on the session bus. The daemon numbers
//! what it shows; the centre keeps which number is which notification, so a
//! newer one replaces it, `remove` closes it, and an `ActionInvoked` comes
//! back as the notification's launch or button argument. Showing and
//! closing happen on a thread of their own, so a slow daemon never holds
//! up the window, and every call gives up after [`CALL_TIMEOUT`].

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError, mpsc},
    time::Duration,
};

use zbus::{
    blocking::{Connection, MessageIterator},
    message::Type as MessageType,
    zvariant::Value,
};

use super::{Activation, App, DEFAULT_ACTION, Notification, body_with_attribution, escape, freedesktop_actions};
use crate::{Error, Result};

/// How long the daemon may take to answer a call: a hung desktop shell
/// costs dove's start at most this.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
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
    connection()
        .ok()
        .and_then(|connection| NotificationsProxyBlocking::new(&connection).ok())
        .is_some_and(|proxy| proxy.get_capabilities().is_ok())
}

/// The session bus, its calls given up after [`CALL_TIMEOUT`].
fn connection() -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::session()?.method_timeout(CALL_TIMEOUT).build()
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

/// What the centre's thread asks the daemon.
enum Job {
    Show { id: String, launch: String, title: String, body: String, actions: Vec<String> },
    Remove(String),
}

pub struct Centre {
    jobs: mpsc::Sender<Job>,
    actions: bool,
    markup: bool,
}

impl Centre {
    pub fn new(app: App, on_activate: Box<dyn Fn(Activation) + Send + Sync>) -> Result<Self> {
        let connection = connection().map_err(|_| Error::Unsupported("a D-Bus session bus"))?;
        let proxy = NotificationsProxyBlocking::new(&connection).map_err(dbus)?;
        let capabilities = proxy.get_capabilities().map_err(|_| Error::Unsupported("a notification daemon"))?;
        let has = |name: &str| capabilities.iter().any(|capability| capability == name);
        let shown = Arc::new(Mutex::new(Shown::default()));
        listen(connection, shown.clone(), on_activate)?;
        let (jobs, todo) = mpsc::channel();
        let (app_name, icon) = (app.name.to_string(), write_icon(&app));
        std::thread::Builder::new().name("notifications-out".into()).spawn(move || serve(&proxy, &app_name, icon, &shown, todo))?;
        Ok(Centre { jobs, actions: has("actions"), markup: has("body-markup") })
    }

    pub fn show(&self, notification: &Notification) -> Result<()> {
        let body = body_with_attribution(notification);
        let body = if self.markup { escape(&body) } else { body };
        let actions = if self.actions { freedesktop_actions(notification) } else { Vec::new() };
        let job = Job::Show {
            id: notification.id.clone(),
            launch: notification.launch.clone(),
            title: notification.title.clone(),
            body,
            actions: actions.into_iter().map(str::to_owned).collect(),
        };
        self.jobs.send(job).map_err(|_| Error::Os("the notifications' thread ended".into()))
    }

    pub fn remove(&self, id: &str) {
        let _ = self.jobs.send(Job::Remove(id.to_owned()));
    }

    pub fn supports_actions(&self) -> bool {
        self.actions
    }
}

/// The centre's thread: each job in turn, until the centre is dropped.
fn serve(
    proxy: &NotificationsProxyBlocking<'static>,
    app_name: &str,
    icon: Option<PathBuf>,
    shown: &Mutex<Shown>,
    jobs: mpsc::Receiver<Job>,
) {
    let lock = || shown.lock().unwrap_or_else(PoisonError::into_inner);
    let icon = icon.map(|icon| icon.to_string_lossy().into_owned()).unwrap_or_default();
    for job in jobs {
        match job {
            Job::Show { id, launch, title, body, actions } => {
                let mut hints = HashMap::new();
                hints.insert("desktop-entry", Value::from(crate::badge::DESKTOP_ENTRY));
                let actions: Vec<&str> = actions.iter().map(String::as_str).collect();
                let replaces = lock().numbers.get(&id).copied().unwrap_or(0);
                match proxy.notify(app_name, replaces, &icon, &title, &body, &actions, hints, -1) {
                    Ok(number) => {
                        let mut shown = lock();
                        shown.forget(replaces);
                        shown.numbers.insert(id.clone(), number);
                        shown.ours.insert(number, (id, launch));
                    }
                    Err(error) => log::warn!("showing a system notification: {error}"),
                }
            }
            Job::Remove(id) => {
                let Some(number) = lock().numbers.get(&id).copied() else { continue };
                lock().forget(number);
                if let Err(error) = proxy.close_notification(number) {
                    log::debug!("closing a notification: {error}");
                }
            }
        }
    }
}

fn dbus(error: zbus::Error) -> Error {
    Error::Os(error.to_string())
}

/// The daemon's signals, on a thread of their own: a click hands back what
/// the notification carries, a close forgets it.
fn listen(connection: Connection, shown: Arc<Mutex<Shown>>, on_activate: Box<dyn Fn(Activation) + Send + Sync>) -> Result<()> {
    let rule =
        zbus::MatchRule::builder().msg_type(MessageType::Signal).interface(SERVICE).and_then(|rule| rule.path(PATH)).map_err(dbus)?.build();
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

/// The app's icon as a file the daemon can read (in a folder only the user
/// can open), or none when it can't be written.
fn write_icon(app: &App) -> Option<PathBuf> {
    let name = format!("{}-notification-icon.png", app.name.to_lowercase());
    crate::icon_file::dir()
        .and_then(|folder| crate::icon_file::write(&folder, &name, app.icon_png))
        .inspect_err(|error| log::debug!("writing the notification icon: {error}"))
        .ok()
}
