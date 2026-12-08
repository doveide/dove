//! The User Notifications framework. It needs an app bundle (outside one
//! `currentNotificationCenter` raises), so [`supported`] asks first. Each
//! notification with buttons gets a category of its own holding them, the
//! framework's way of carrying buttons; a click comes back to the centre's
//! delegate as the notification's id and the button's identifier (the
//! button's argument), or the default action (the launch).

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use block2::RcBlock;
use objc2::{
    AllocAnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest,
    UNNotificationResponse, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use super::{Activation, App, Notification};
use crate::{Error, Result};

/// Whether this process is an app bundle the framework will serve.
pub fn supported() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some() && bundle.bundlePath().to_string().ends_with(".app")
}

/// The id → launch of what is shown, which the delegate reads on a click.
type Launches = Arc<Mutex<HashMap<String, String>>>;

struct Ivars {
    on_activate: Box<dyn Fn(Activation) + Send + Sync>,
    launches: Launches,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `Delegate` does
    // not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        /// Shown while the app is in front too: the app decides when to
        /// post, not the framework.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(&self, _center: &UNUserNotificationCenter, response: &UNNotificationResponse, completion: &block2::DynBlock<dyn Fn()>) {
            let id = response.notification().request().identifier().to_string();
            let action = response.actionIdentifier();
            // SAFETY: constant strings the framework exports.
            let (default, dismiss) = unsafe { (UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier) };
            let argument = if &*action == default {
                self.ivars().launches.lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned()
            } else if &*action == dismiss {
                None
            } else {
                Some(action.to_string())
            };
            if let Some(argument) = argument {
                (self.ivars().on_activate)(Activation { id, argument });
            }
            completion.call(());
        }
    }
);

impl Delegate {
    fn new(ivars: Ivars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }
}

pub struct Centre {
    center: Retained<UNUserNotificationCenter>,
    /// Held: the centre keeps its delegate weakly.
    _delegate: Retained<Delegate>,
    launches: Launches,
    /// The categories of the notifications with buttons, by their id.
    categories: RefCell<HashMap<String, Retained<UNNotificationCategory>>>,
}

impl Centre {
    pub fn new(app: App, on_activate: Box<dyn Fn(Activation) + Send + Sync>) -> Result<Self> {
        if !supported() {
            return Err(Error::Unsupported("notifications outside the app bundle"));
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let launches = Launches::default();
        let delegate = Delegate::new(Ivars { on_activate, launches: launches.clone() });
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        let name = app.name;
        let answered = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
            if !granted.as_bool() {
                log::info!("macOS notifications are off for {name}");
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &answered);
        Ok(Centre { center, _delegate: delegate, launches, categories: RefCell::default() })
    }

    pub fn show(&self, notification: &Notification) -> Result<()> {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&notification.title));
        content.setBody(&NSString::from_str(&notification.body));
        if let Some(attribution) = &notification.attribution {
            content.setSubtitle(&NSString::from_str(attribution));
        }
        self.set_category(notification);
        if self.categories.borrow().contains_key(&notification.id) {
            content.setCategoryIdentifier(&category_id(&notification.id));
        }
        self.lock().insert(notification.id.clone(), notification.launch.clone());
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&notification.id), &content, None);
        let id = notification.id.clone();
        let added = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: the framework hands a valid error or null.
            if let Some(error) = unsafe { error.as_ref() } {
                log::warn!("showing macOS notification {id}: {}", error.localizedDescription());
            }
        });
        self.center.addNotificationRequest_withCompletionHandler(&request, Some(&added));
        Ok(())
    }

    pub fn remove(&self, id: &str) {
        if self.lock().remove(id).is_none() {
            return;
        }
        let ids = NSArray::from_retained_slice(&[NSString::from_str(id)]);
        self.center.removeDeliveredNotificationsWithIdentifiers(&ids);
        self.center.removePendingNotificationRequestsWithIdentifiers(&ids);
        if self.categories.borrow_mut().remove(id).is_some() {
            self.publish_categories();
        }
    }

    pub fn supports_actions(&self) -> bool {
        true
    }

    /// Keep `notification`'s buttons as its category (none without
    /// buttons), and hand the framework every category.
    fn set_category(&self, notification: &Notification) {
        let category = (!notification.actions.is_empty()).then(|| {
            let actions: Vec<Retained<UNNotificationAction>> = notification
                .actions
                .iter()
                .map(|action| {
                    UNNotificationAction::actionWithIdentifier_title_options(
                        &NSString::from_str(&action.argument),
                        &NSString::from_str(&action.label),
                        UNNotificationActionOptions::Foreground,
                    )
                })
                .collect();
            UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                &category_id(&notification.id),
                &NSArray::from_retained_slice(&actions),
                &NSArray::new(),
                UNNotificationCategoryOptions::empty(),
            )
        });
        let changed = match category {
            Some(category) => {
                self.categories.borrow_mut().insert(notification.id.clone(), category);
                true
            }
            None => self.categories.borrow_mut().remove(&notification.id).is_some(),
        };
        if changed {
            self.publish_categories();
        }
    }

    fn publish_categories(&self) {
        let all: Vec<Retained<UNNotificationCategory>> = self.categories.borrow().values().cloned().collect();
        self.center.setNotificationCategories(&NSSet::from_retained_slice(&all));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.launches.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The category holding notification `id`'s buttons.
fn category_id(id: &str) -> Retained<NSString> {
    NSString::from_str(&format!("buttons.{id}"))
}
