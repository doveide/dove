//! WinRT toasts under the app's own AppUserModelId.

use std::{cell::RefCell, collections::HashMap, mem::ManuallyDrop, sync::Arc};

use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier},
    Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegSetValueExW,
    },
    core::{HSTRING, IInspectable, Interface as _, PCWSTR, Ref},
};

use super::{Activation, App, Notification, xml};
use crate::{Error, Result};

/// The group every toast is tagged in.
const GROUP: &str = "dove";

pub fn supported() -> bool {
    true
}

fn os(error: windows::core::Error) -> Error {
    Error::Os(error.message())
}

/// The COM objects are never released. A centre kept in a thread-local is
/// dropped inside `ExitProcess`, after every other thread is gone;
/// releasing a toast notifier there makes a cross-apartment call that is
/// never answered, so the app's last thread waited forever and the process
/// never ended (nor could it be killed: it was already exiting).
pub struct Centre {
    app_id: HSTRING,
    notifier: ManuallyDrop<ToastNotifier>,
    /// Shown toasts, kept so their clicks still arrive.
    shown: ManuallyDrop<RefCell<HashMap<String, ToastNotification>>>,
    on_activate: Arc<dyn Fn(Activation) + Send + Sync>,
}

impl Centre {
    pub fn new(app: App, on_activate: Box<dyn Fn(Activation) + Send + Sync>) -> Result<Self> {
        if let Err(error) = register(&app) {
            log::warn!("registering {} for Windows notifications: {error}", app.name);
        }
        let app_id = HSTRING::from(app.id);
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&app_id).map_err(os)?;
        Ok(Centre {
            app_id,
            notifier: ManuallyDrop::new(notifier),
            shown: ManuallyDrop::new(RefCell::new(HashMap::new())),
            on_activate: on_activate.into(),
        })
    }

    pub fn show(&self, notification: &Notification) -> Result<()> {
        let document = XmlDocument::new().map_err(os)?;
        document.LoadXml(&HSTRING::from(xml::toast(notification))).map_err(os)?;
        let toast = ToastNotification::CreateToastNotification(&document).map_err(os)?;
        toast.SetTag(&HSTRING::from(notification.id.as_str())).map_err(os)?;
        toast.SetGroup(&HSTRING::from(GROUP)).map_err(os)?;
        let on_activate = self.on_activate.clone();
        let (id, launch) = (notification.id.clone(), notification.launch.clone());
        toast
            .Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                move |_: Ref<ToastNotification>, args: Ref<IInspectable>| {
                    // A button's arguments; a click on the body has none of its
                    // own and hands back the launch.
                    let argument = args
                        .as_ref()
                        .and_then(|args| args.cast::<ToastActivatedEventArgs>().ok())
                        .and_then(|args| args.Arguments().ok())
                        .map(|argument| argument.to_string())
                        .filter(|argument| !argument.is_empty())
                        .unwrap_or_else(|| launch.clone());
                    on_activate(Activation { id: id.clone(), argument });
                    Ok(())
                },
            ))
            .map_err(os)?;
        self.notifier.Show(&toast).map_err(os)?;
        self.shown.borrow_mut().insert(notification.id.clone(), toast);
        Ok(())
    }

    pub fn remove(&self, id: &str) {
        if self.shown.borrow_mut().remove(id).is_none() {
            return;
        }
        let removed = ToastNotificationManager::History()
            .and_then(|history| history.RemoveGroupedTagWithId(&HSTRING::from(id), &HSTRING::from(GROUP), &self.app_id));
        if let Err(error) = removed {
            log::debug!("taking a Windows notification away: {error}");
        }
    }

    pub fn supports_actions(&self) -> bool {
        true
    }
}

/// The app id's name and icon, for the user. The icon stays in dove's own
/// folder under `%LOCALAPPDATA%`, where nothing cleans it away.
fn register(app: &App) -> Result<()> {
    let folder = dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove");
    let icon = folder.join(format!("{}-notification-icon.png", app.name.to_lowercase()));
    if std::fs::metadata(&icon).map(|meta| meta.len()).ok() != Some(app.icon_png.len() as u64) {
        std::fs::create_dir_all(&folder)?;
        std::fs::write(&icon, app.icon_png)?;
    }
    let path = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{}", app.id));
    let mut key = HKEY::default();
    // SAFETY: plain registry calls on a key this function opens and closes.
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()
        .map_err(os)?;
        let set = |name: &str, value: &str| {
            let name = HSTRING::from(name);
            let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
            RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes)).ok()
        };
        let named = set("DisplayName", app.name);
        let iconed = set("IconUri", &icon.to_string_lossy());
        let _ = RegCloseKey(key);
        named.map_err(os)?;
        iconed.map_err(os)?;
    }
    Ok(())
}
