//! Windows notifications (sheet 169739 "From Windows" and "Many at once"):
//! WinRT toasts under Dove's own app id, with the notification's one
//! useful button (or two), shown while you're in another app. A click on
//! one brings Dove to the front on what it is about; a button does what it
//! says. A notification taken off the list (its request was answered)
//! leaves Windows' list too.
//!
//! Dove isn't a packaged app: its app id is registered for the user under
//! `HKCU\Software\Classes\AppUserModelId` (name and icon), which is what
//! Windows needs to show its toasts. Clicks arrive on a Windows thread and
//! are handed to the app's.

use gpui_kit::*;

use super::{Batch, Kind};
use crate::settings::store;

/// What a click or a button asks for, as the toast carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activation {
    /// Open what notification `id` is about.
    Open(u64),
    /// Button `ix` of notification `id`.
    Act(u64, usize),
    /// "Review all": the tasks of a gathered notification.
    ReviewAll(Vec<u64>),
    /// "Open Dove".
    Dove,
}

impl Activation {
    pub fn encode(&self) -> String {
        match self {
            Activation::Open(id) => format!("open:{id}"),
            Activation::Act(id, ix) => format!("act:{id}:{ix}"),
            Activation::ReviewAll(ids) => format!("all:{}", ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")),
            Activation::Dove => "dove".into(),
        }
    }

    pub fn decode(text: &str) -> Option<Self> {
        let (head, rest) = text.split_once(':').unwrap_or((text, ""));
        match head {
            "open" => rest.parse().ok().map(Activation::Open),
            "act" => {
                let (id, ix) = rest.split_once(':')?;
                Some(Activation::Act(id.parse().ok()?, ix.parse().ok()?))
            }
            "all" => rest.split(',').map(|id| id.parse().ok()).collect::<Option<Vec<u64>>>().map(Activation::ReviewAll),
            "dove" => Some(Activation::Dove),
            _ => None,
        }
    }
}

/// One toast's words and buttons.
#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub tag: String,
    pub title: String,
    pub body: String,
    /// Said small under the app's name: the project.
    pub attribution: Option<String>,
    pub launch: Activation,
    pub buttons: Vec<(String, Activation)>,
}

/// The toast for `batch`, as Settings › Notifications says (details and
/// buttons on or off).
pub fn toast_for(batch: &Batch, details: bool, buttons: bool, cx: &App) -> Option<Toast> {
    match batch {
        Batch::One(id) => {
            let entry = super::entry(*id, cx)?;
            let notice = &entry.notice;
            let (title, body) = if details {
                notice.windows.clone().map_or_else(|| (notice.title.to_string(), notice.detail.to_string()), |(title, body)| (title.to_string(), body.to_string()))
            } else {
                (notice.kind.plain().to_string(), String::new())
            };
            let shown = if buttons { buttons_for(*id, notice.kind, notice.actions.iter().map(|action| action.label.as_ref())) } else { Vec::new() };
            Some(Toast {
                tag: id.to_string(),
                title,
                body,
                attribution: notice.project.as_ref().map(ToString::to_string),
                launch: Activation::Open(*id),
                buttons: shown,
            })
        }
        Batch::Finished(ids) => {
            let titles: Vec<String> = ids
                .iter()
                .filter_map(|id| super::entry(*id, cx))
                .map(|entry| entry.notice.title.trim_end_matches(" is ready to review").to_string())
                .collect();
            let shown = if buttons {
                vec![("Review all".to_string(), Activation::ReviewAll(ids.clone())), ("Open Dove".to_string(), Activation::Dove)]
            } else {
                Vec::new()
            };
            Some(Toast {
                tag: ids.first().map(u64::to_string).unwrap_or_default(),
                title: format!("{} tasks finished while you were away", ids.len()),
                body: if details { titles.join(" · ") } else { String::new() },
                attribution: None,
                launch: Activation::ReviewAll(ids.clone()),
                buttons: shown,
            })
        }
    }
}

/// The buttons of notification `id`'s toast, from its actions' labels: a
/// permission's toast allows once or opens it; denying is done in Dove,
/// where you see what you deny. What needs you can always be opened.
fn buttons_for<'a>(id: u64, kind: Kind, labels: impl Iterator<Item = &'a str>) -> Vec<(String, Activation)> {
    let mut shown = Vec::new();
    for (ix, label) in labels.enumerate() {
        match label {
            "Deny" => {}
            "Allow" => shown.push(("Allow once".to_string(), Activation::Act(id, ix))),
            label => shown.push((label.to_string(), Activation::Act(id, ix))),
        }
    }
    if kind == Kind::NeedsYou && !shown.iter().any(|(label, _)| label == "Open") {
        shown.push(("Open Dove".into(), Activation::Open(id)));
    }
    shown
}

/// The toast's XML.
pub fn xml(toast: &Toast) -> String {
    let mut out = format!(r#"<toast launch="{}" activationType="foreground"><visual><binding template="ToastGeneric">"#, escape(&toast.launch.encode()));
    out.push_str(&format!("<text>{}</text>", escape(&toast.title)));
    if !toast.body.is_empty() {
        out.push_str(&format!("<text>{}</text>", escape(&toast.body)));
    }
    if let Some(attribution) = &toast.attribution {
        out.push_str(&format!(r#"<text placement="attribution">{}</text>"#, escape(attribution)));
    }
    out.push_str("</binding></visual>");
    if !toast.buttons.is_empty() {
        out.push_str("<actions>");
        for (label, activation) in &toast.buttons {
            out.push_str(&format!(
                r#"<action content="{}" arguments="{}" activationType="foreground"/>"#,
                escape(label),
                escape(&activation.encode())
            ));
        }
        out.push_str("</actions>");
    }
    out.push_str("</toast>");
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Ready the Windows side and take clicks (once, from [`super::init`]).
pub fn init(cx: &mut App) {
    let (sender, receiver) = smol::channel::unbounded::<String>();
    imp::init(sender);
    cx.spawn(async move |cx| {
        while let Ok(argument) = receiver.recv().await {
            let Some(activation) = Activation::decode(&argument) else { continue };
            cx.update(|cx| activated(activation, cx));
        }
    })
    .detach();
}

/// A click on a toast or one of its buttons.
fn activated(activation: Activation, cx: &mut App) {
    log::info!("Windows notification clicked: {activation:?}");
    super::in_window(
        move |window, cx| match activation {
            Activation::Open(id) => super::open(id, window, cx),
            Activation::Act(id, ix) => super::act(id, ix, window, cx),
            Activation::ReviewAll(ids) => {
                for id in ids {
                    super::mark_read(id, cx);
                }
                window.dispatch_action(Box::new(crate::actions::ShowAgentsView), cx);
            }
            Activation::Dove => {}
        },
        cx,
    );
}

/// Show `batch` through Windows.
pub fn show(batch: &Batch, cx: &App) {
    let details: bool = store::get(super::ids::DETAILS, None);
    let buttons: bool = store::get(super::ids::BUTTONS, None);
    if let Some(toast) = toast_for(batch, details, buttons, cx) {
        imp::show(&toast);
    }
}

/// Take notification `id`'s toast off Windows' list.
pub fn remove(id: u64) {
    imp::remove(&id.to_string());
}

#[cfg(not(windows))]
mod imp {
    pub fn init(_: smol::channel::Sender<String>) {}
    pub fn show(_: &super::Toast) {}
    pub fn remove(_: &str) {}
}

#[cfg(windows)]
mod imp {
    use std::{cell::RefCell, collections::HashMap, mem::ManuallyDrop};

    use windows::{
        Data::Xml::Dom::XmlDocument,
        Foundation::TypedEventHandler,
        UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier},
        Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegSetValueExW},
        core::{HSTRING, IInspectable, Interface as _, PCWSTR, Ref},
    };

    use super::Toast;

    /// Dove's app id, under which its toasts show.
    const APP_ID: &str = "Dove.Editor";
    /// The group every toast is tagged in.
    const GROUP: &str = "dove";
    /// The app icon Windows shows on them.
    const ICON: &[u8] = include_bytes!("../../../../assets/brand/app-icon-dark-256.png");

    // The COM objects are never dropped. A thread-local's destructor runs
    // inside `ExitProcess`, after every other thread is gone; releasing a
    // toast notifier there makes a cross-apartment call that is never
    // answered, so dove's last thread waited forever and the process never
    // ended (nor could it be killed: it was already exiting).
    thread_local! {
        static NOTIFIER: ManuallyDrop<RefCell<Option<ToastNotifier>>> = const { ManuallyDrop::new(RefCell::new(None)) };
        /// Shown toasts, kept so their clicks still arrive.
        static SHOWN: ManuallyDrop<RefCell<HashMap<String, ToastNotification>>> = ManuallyDrop::new(RefCell::new(HashMap::new()));
        static CLICKS: RefCell<Option<smol::channel::Sender<String>>> = const { RefCell::new(None) };
    }

    pub fn init(sender: smol::channel::Sender<String>) {
        CLICKS.with(|clicks| *clicks.borrow_mut() = Some(sender));
        if let Err(error) = register() {
            log::warn!("registering Dove for Windows notifications: {error:#}");
        }
        match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID)) {
            Ok(notifier) => NOTIFIER.with(|cell| *cell.borrow_mut() = Some(notifier)),
            Err(error) => log::warn!("Windows notifications unavailable: {error}"),
        }
    }

    /// The app id's name and icon, for the user.
    fn register() -> anyhow::Result<()> {
        let icon = std::env::temp_dir().join("dove-notification-icon.png");
        if std::fs::metadata(&icon).map(|meta| meta.len()).ok() != Some(ICON.len() as u64) {
            std::fs::write(&icon, ICON)?;
        }
        let path = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
        let mut key = HKEY::default();
        // SAFETY: plain registry calls on a key this function opens and closes.
        unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None).ok()?;
            let set = |name: &str, value: &str| {
                let name = HSTRING::from(name);
                let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
                RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes)).ok()
            };
            let named = set("DisplayName", "Dove");
            let iconed = set("IconUri", &icon.to_string_lossy());
            let _ = RegCloseKey(key);
            named?;
            iconed?;
        }
        Ok(())
    }

    pub fn show(toast: &Toast) {
        let shown = NOTIFIER.with(|cell| -> windows::core::Result<()> {
            let notifier = cell.borrow();
            let Some(notifier) = notifier.as_ref() else { return Ok(()) };
            let document = XmlDocument::new()?;
            document.LoadXml(&HSTRING::from(super::xml(toast)))?;
            let notification = ToastNotification::CreateToastNotification(&document)?;
            notification.SetTag(&HSTRING::from(toast.tag.as_str()))?;
            notification.SetGroup(&HSTRING::from(GROUP))?;
            let clicks = CLICKS.with(|clicks| clicks.borrow().clone());
            let launch = toast.launch.encode();
            notification.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                move |_: Ref<ToastNotification>, args: Ref<IInspectable>| {
                    // A button's arguments; a click on the body has none
                    // of its own and opens what the toast is about.
                    let argument = args
                        .as_ref()
                        .and_then(|args| args.cast::<ToastActivatedEventArgs>().ok())
                        .and_then(|args| args.Arguments().ok())
                        .map(|argument| argument.to_string())
                        .filter(|argument| !argument.is_empty())
                        .unwrap_or_else(|| launch.clone());
                    if let Some(clicks) = &clicks {
                        let _ = clicks.try_send(argument);
                    }
                    Ok(())
                },
            ))?;
            notifier.Show(&notification)?;
            SHOWN.with(|shown| shown.borrow_mut().insert(toast.tag.clone(), notification));
            Ok(())
        });
        if let Err(error) = shown {
            log::warn!("showing a Windows notification: {error}");
        }
    }

    pub fn remove(tag: &str) {
        if SHOWN.with(|shown| shown.borrow_mut().remove(tag)).is_none() {
            return;
        }
        let removed = ToastNotificationManager::History()
            .and_then(|history| history.RemoveGroupedTagWithId(&HSTRING::from(tag), &HSTRING::from(GROUP), &HSTRING::from(APP_ID)));
        if let Err(error) = removed {
            log::debug!("taking a Windows notification away: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn clicks_come_back_as_they_went() {
        for activation in [Activation::Open(7), Activation::Act(7, 1), Activation::ReviewAll(vec![1, 3, 4]), Activation::Dove] {
            assert_eq!(Activation::decode(&activation.encode()), Some(activation));
        }
        assert_eq!(Activation::decode("act:7"), None);
        assert_eq!(Activation::decode("anything"), None);
    }

    #[test]
    fn a_toast_escapes_its_words_and_carries_its_buttons() {
        let toast = Toast {
            tag: "3".into(),
            title: "Reviewer wants to run cargo test <a> & \"b\"".into(),
            body: "gutter debounce".into(),
            attribution: Some("dove".into()),
            launch: Activation::Open(3),
            buttons: vec![("Allow once".into(), Activation::Act(3, 1)), ("Open".into(), Activation::Open(3))],
        };
        let xml = xml(&toast);
        assert!(xml.contains("cargo test &lt;a&gt; &amp; &quot;b&quot;"));
        assert!(xml.contains(r#"<action content="Allow once" arguments="act:3:1""#));
        assert!(xml.contains(r#"launch="open:3""#));
        assert!(xml.contains(r#"placement="attribution">dove<"#));
    }

    /// "Allow once" on a permission's toast comes back, through the
    /// arguments Windows hands its click, as the notice's own Allow (what
    /// the bell's and the banner's Allow run); Deny stays in Dove.
    #[test]
    fn allow_once_comes_back_as_the_permissions_allow() {
        let buttons = buttons_for(4, Kind::NeedsYou, ["Deny", "Allow"].into_iter());
        assert_eq!(buttons, vec![("Allow once".to_string(), Activation::Act(4, 1)), ("Open Dove".to_string(), Activation::Open(4))]);
        let toast = Toast { tag: "4".into(), title: String::new(), body: String::new(), attribution: None, launch: Activation::Open(4), buttons };
        let xml = xml(&toast);
        let arguments = xml.split(r#"<action content="Allow once" arguments=""#).nth(1).and_then(|rest| rest.split('"').next());
        assert_eq!(arguments.and_then(Activation::decode), Some(Activation::Act(4, 1)));
        let question = buttons_for(5, Kind::NeedsYou, ["Open"].into_iter());
        assert_eq!(question, vec![("Open".to_string(), Activation::Act(5, 0))], "a question opens, no second Open");
    }
}
