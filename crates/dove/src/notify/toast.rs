//! The system's notifications (sheet 169739 "From Windows" and "Many at
//! once"): the notification's one useful button (or two), shown by the OS
//! while you're in another app. A click on one brings Dove to the front on
//! what it is about; a button does what it says. A notification taken off
//! the list (its request was answered) leaves the OS's list too.
//!
//! The OS side is [`dove_os::notify`]; here is what they say and what their
//! clicks do. Where the OS can't show Dove's notifications (macOS outside
//! the app bundle, Linux without a notification daemon) [`available`] is
//! false: they then go where Dove shows them itself, and Settings says why.

use std::cell::RefCell;

use dove_os::notify::{Action, App as OsApp, Centre, Notification};
use gpui_kit::*;

use super::{Batch, Kind};
use crate::settings::store;

/// Dove's app id (Windows' AppUserModelId), under which its notifications
/// show.
const APP_ID: &str = "Dove.Editor";
/// Dove's app icon, on its notifications.
const ICON: &[u8] = include_bytes!("../../../../assets/brand/app-icon-dark-256.png");

thread_local! {
    /// The OS's notification centre, made by [`init`]; none where the OS
    /// can't show Dove's notifications.
    static CENTRE: RefCell<Option<Centre>> = const { RefCell::new(None) };
}

/// What a click or a button asks for, as the notification carries it.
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
    /// An agent the desktop dock told about: its session's entity id and
    /// its worker.
    Agent(u64, Option<String>),
}

impl Activation {
    pub fn encode(&self) -> String {
        match self {
            Activation::Open(id) => format!("open:{id}"),
            Activation::Act(id, ix) => format!("act:{id}:{ix}"),
            Activation::ReviewAll(ids) => format!("all:{}", ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")),
            Activation::Dove => "dove".into(),
            Activation::Agent(session, None) => format!("agent:{session}"),
            Activation::Agent(session, Some(worker)) => format!("agent:{session}:{worker}"),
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
            "agent" => {
                let (session, worker) = rest.split_once(':').map_or((rest, None), |(session, worker)| (session, Some(worker.to_string())));
                Some(Activation::Agent(session.parse().ok()?, worker))
            }
            _ => None,
        }
    }
}

/// A notification: its id, words, what a click on it does and its buttons.
pub fn notification(
    id: String,
    title: String,
    body: String,
    attribution: Option<String>,
    launch: &Activation,
    buttons: &[(String, Activation)],
) -> Notification {
    Notification {
        id,
        title,
        body,
        attribution,
        launch: launch.encode(),
        actions: buttons.iter().map(|(label, activation)| Action { label: label.clone(), argument: activation.encode() }).collect(),
    }
}

/// The notification for `batch`, as Settings › Notifications says (details
/// and buttons on or off).
pub fn notification_for(batch: &Batch, details: bool, buttons: bool, cx: &App) -> Option<Notification> {
    match batch {
        Batch::One(id) => {
            let entry = super::entry(*id, cx)?;
            let notice = &entry.notice;
            let (title, body) = if details {
                notice.windows.clone().map_or_else(
                    || (notice.title.to_string(), notice.detail.to_string()),
                    |(title, body)| (title.to_string(), body.to_string()),
                )
            } else {
                (notice.kind.plain().to_string(), String::new())
            };
            let shown =
                if buttons { buttons_for(*id, notice.kind, notice.actions.iter().map(|action| action.label.as_ref())) } else { Vec::new() };
            Some(notification(
                id.to_string(),
                title,
                body,
                notice.project.as_ref().map(ToString::to_string),
                &Activation::Open(*id),
                &shown,
            ))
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
            Some(notification(
                ids.first().map(u64::to_string).unwrap_or_default(),
                format!("{} tasks finished while you were away", ids.len()),
                if details { titles.join(" · ") } else { String::new() },
                None,
                &Activation::ReviewAll(ids.clone()),
                &shown,
            ))
        }
    }
}

/// The buttons of notification `id`, from its actions' labels: a
/// permission's notification allows once or opens it; denying is done in
/// Dove, where you see what you deny. What needs you can always be opened.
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

/// Ready the OS's side and take clicks (once, from [`super::init`]).
pub fn init(cx: &mut App) {
    let (sender, receiver) = smol::channel::unbounded::<String>();
    let app = OsApp { id: APP_ID, name: "Dove", icon_png: ICON };
    match Centre::new(app, move |activation| {
        let _ = sender.try_send(activation.argument);
    }) {
        Ok(centre) => CENTRE.with(|cell| *cell.borrow_mut() = Some(centre)),
        Err(error) => log::info!("system notifications unavailable: {error}"),
    }
    cx.spawn(async move |cx| {
        while let Ok(argument) = receiver.recv().await {
            let Some(activation) = Activation::decode(&argument) else { continue };
            cx.update(|cx| activated(activation, cx));
        }
    })
    .detach();
}

/// Whether the OS shows Dove's notifications here: there is a centre, and
/// the OS hasn't turned them off for Dove ([`turned_off`]).
pub fn available() -> bool {
    CENTRE.with(|cell| cell.borrow().as_ref().is_some_and(Centre::allowed))
}

/// Whether the OS could show Dove's notifications but has them turned off
/// for it (macOS: refused at the first prompt, or in System Settings).
pub fn turned_off() -> bool {
    CENTRE.with(|cell| cell.borrow().as_ref().is_some_and(|centre| !centre.allowed()))
}

/// A click on a notification or one of its buttons.
fn activated(activation: Activation, cx: &mut App) {
    log::info!("system notification clicked: {activation:?}");
    if let Activation::Agent(session, worker) = activation {
        crate::desktop_dock::DesktopDock::open_agent_by_id(session, worker.map(Into::into), cx);
        return;
    }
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
            Activation::Dove | Activation::Agent(..) => {}
        },
        cx,
    );
}

/// Show `batch` through the OS.
pub fn show(batch: &Batch, cx: &App) {
    let details: bool = store::get(super::ids::DETAILS, None);
    let buttons: bool = store::get(super::ids::BUTTONS, None);
    if let Some(notification) = notification_for(batch, details, buttons, cx) {
        post(&notification);
    }
}

/// Show `notification` through the OS (where it shows Dove's).
pub fn post(notification: &Notification) {
    CENTRE.with(|cell| {
        if let Some(centre) = cell.borrow().as_ref()
            && let Err(error) = centre.show(notification)
        {
            log::warn!("showing a system notification: {error}");
        }
    });
}

/// Take notification `id` off the OS's list.
pub fn remove(id: u64) {
    remove_id(&id.to_string());
}

/// Take the notification shown under `id` off the OS's list.
pub fn remove_id(id: &str) {
    CENTRE.with(|cell| {
        if let Some(centre) = cell.borrow().as_ref() {
            centre.remove(id);
        }
    });
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn clicks_come_back_as_they_went() {
        for activation in [
            Activation::Open(7),
            Activation::Act(7, 1),
            Activation::ReviewAll(vec![1, 3, 4]),
            Activation::Dove,
            Activation::Agent(12, None),
            Activation::Agent(12, Some("tests:unit".into())),
        ] {
            assert_eq!(Activation::decode(&activation.encode()), Some(activation));
        }
        assert_eq!(Activation::decode("act:7"), None);
        assert_eq!(Activation::decode("anything"), None);
    }

    /// "Allow once" on a permission's notification comes back, through the
    /// argument the OS hands its click, as the notice's own Allow (what the
    /// bell's and the banner's Allow run); Deny stays in Dove.
    #[test]
    fn allow_once_comes_back_as_the_permissions_allow() {
        let buttons = buttons_for(4, Kind::NeedsYou, ["Deny", "Allow"].into_iter());
        assert_eq!(buttons, vec![("Allow once".to_string(), Activation::Act(4, 1)), ("Open Dove".to_string(), Activation::Open(4))]);
        let shown = notification("4".into(), String::new(), String::new(), Some("dove".into()), &Activation::Open(4), &buttons);
        let allow = shown.actions.iter().find(|action| action.label == "Allow once").map(|action| action.argument.as_str());
        assert_eq!(allow.and_then(Activation::decode), Some(Activation::Act(4, 1)));
        assert_eq!(Activation::decode(&shown.launch), Some(Activation::Open(4)));
        let question = buttons_for(5, Kind::NeedsYou, ["Open"].into_iter());
        assert_eq!(question, vec![("Open".to_string(), Activation::Act(5, 0))], "a question opens, no second Open");
    }
}
