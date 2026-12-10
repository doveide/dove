use std::{cell::Cell, path::PathBuf};

use block2::RcBlock;
use objc2::{class, msg_send, rc::Retained};
use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel, NSView, NSWindow};
use objc2_foundation::{NSString, NSURL};

use super::{Handle, OpenOptions};
use crate::{Error, Result};

pub fn supported() -> bool {
    true
}

pub fn open_paths(owner: Option<Handle>, options: OpenOptions, done: Box<dyn FnOnce(Result<Option<Vec<PathBuf>>>) + Send>) {
    // AppKit can return nil despite objc2's nonnull annotation on
    // `NSOpenPanel::openPanel`; match gpui-macos and use `msg_send!`.
    // SAFETY: called on the main thread; `openPanel` returns a retained `NSOpenPanel` or nil.
    let panel: Option<Retained<NSOpenPanel>> = unsafe { msg_send![class!(NSOpenPanel), openPanel] };
    let Some(panel) = panel else {
        done(Err(Error::Os("macOS could not create the open dialog".into())));
        return;
    };
    panel.setCanChooseFiles(options.files);
    panel.setCanChooseDirectories(options.directories);
    panel.setAllowsMultipleSelection(options.multiple);
    panel.setCanCreateDirectories(true);
    panel.setResolvesAliases(false);
    if let Some(dir) = options.directory.filter(|dir| dir.is_dir()) {
        panel.setDirectoryURL(NSURL::from_directory_path(&dir).as_deref());
    }
    if let Some(prompt) = options.prompt.as_deref() {
        panel.setPrompt(Some(&NSString::from_str(prompt)));
    }
    let owner_window: Option<Retained<NSWindow>> = owner.and_then(|handle| match handle {
        Handle::AppKit(appkit) => {
            let view = appkit.ns_view.cast::<NSView>();
            // SAFETY: `ns_view` is a live `NSView` owned by the GPUI window on the main thread.
            unsafe { view.as_ref() }.window()
        }
        _ => None,
    });
    let done = Cell::new(Some(done));
    let handler = RcBlock::new({
        let panel = panel.clone();
        move |response: NSModalResponse| {
            let Some(done) = done.take() else {
                return;
            };
            let result = (response == NSModalResponseOK)
                .then(|| panel.URLs().iter().filter(|url| url.isFileURL()).filter_map(|url| url.to_file_path()).collect::<Vec<_>>());
            done(Ok(result));
        }
    });
    match owner_window {
        Some(window) => panel.beginSheetModalForWindow_completionHandler(&window, &handler),
        None => panel.beginWithCompletionHandler(&handler),
    }
}
