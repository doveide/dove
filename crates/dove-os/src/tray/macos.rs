//! An `NSStatusItem` in the menu bar. Its menu is native: the status lines
//! greyed out, a separator, then the items, each telling a small target
//! object its index (the item's tag).

use std::sync::Arc;

use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, NSObjectProtocol},
    sel,
};
use objc2_app_kit::{NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::{NSData, NSSize, NSString};

use super::{Event, Menu};
use crate::{Error, Result};

pub fn supported() -> bool {
    true
}

type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `Target` does not
    // implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = OnEvent]
    struct Target;

    impl Target {
        #[unsafe(method(itemChosen:))]
        fn item_chosen(&self, sender: &NSMenuItem) {
            if let Ok(ix) = usize::try_from(sender.tag()) {
                (self.ivars())(Event::Item(ix));
            }
        }
    }

    unsafe impl NSObjectProtocol for Target {}
);

impl Target {
    fn new(mtm: MainThreadMarker, on_event: OnEvent) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(on_event);
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }
}

pub struct Tray {
    item: Retained<NSStatusItem>,
    target: Retained<Target>,
    mtm: MainThreadMarker,
}

impl Tray {
    pub fn new(icon_png: &'static [u8], tooltip: &str, menu: &Menu, on_event: Box<dyn Fn(Event) + Send + Sync>) -> Result<Self> {
        let mtm = MainThreadMarker::new().ok_or_else(|| Error::Os("the menu bar item is made on the main thread".into()))?;
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            match NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(icon_png)) {
                Some(image) => {
                    // The menu bar's height, less its margins.
                    image.setSize(NSSize::new(18., 18.));
                    button.setImage(Some(&image));
                }
                None => button.setTitle(&NSString::from_str("Dove")),
            }
        }
        let target = Target::new(mtm, on_event.into());
        let mut tray = Tray { item, target, mtm };
        tray.update(tooltip, menu)?;
        Ok(tray)
    }

    pub fn update(&mut self, tooltip: &str, menu: &Menu) -> Result<()> {
        let mtm = self.mtm;
        if let Some(button) = self.item.button(mtm) {
            button.setToolTip(Some(&NSString::from_str(tooltip)));
        }
        let native = NSMenu::new(mtm);
        native.setAutoenablesItems(false);
        for line in &menu.lines {
            let entry = NSMenuItem::new(mtm);
            entry.setTitle(&NSString::from_str(line));
            entry.setEnabled(false);
            native.addItem(&entry);
        }
        if !menu.lines.is_empty() {
            native.addItem(&NSMenuItem::separatorItem(mtm));
        }
        for (ix, label) in menu.items.iter().enumerate() {
            // SAFETY: `itemChosen:` is `Target`'s, which takes the item.
            let entry = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(label),
                    Some(sel!(itemChosen:)),
                    &NSString::new(),
                )
            };
            // SAFETY: the target is the class the selector belongs to, and
            // lives as long as the menu (both are the tray's).
            unsafe { entry.setTarget(Some(&self.target)) };
            entry.setTag(ix as isize);
            native.addItem(&entry);
        }
        self.item.setMenu(Some(&native));
        Ok(())
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}
