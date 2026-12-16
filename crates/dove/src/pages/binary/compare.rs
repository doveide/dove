//! Compare two builds (frame C1): Files' Compare with… and Ctrl K's
//! Compare with another build… ([`crate::binary::CompareWith`]) open a
//! compare document beside the binary's: the editor group spans the window
//! (the bottom panel and the agents panel step aside while it is in
//! front), the sidebar lists the functions that changed, came or went, and
//! the document shows the selected one's C in both builds side by side.
//!
//! A file that changed on disk (state 08, [`changed`]) is compared the same
//! way, with the version Dove first read.

pub mod changed;
mod comparison;
pub mod document;
mod model;
pub mod sidebar;

use std::path::PathBuf;

use gpui_kit::*;

pub use comparison::Other;
pub use document::{CompareDocument, KIND};

use crate::binary::{
    CompareWith,
    session::{BinaryKey, BinarySession, Page},
};

/// The page of `key`'s comparison with `other`.
pub fn page(other: &Other) -> Page {
    Page { kind: KIND.name, key: other.key() }
}

/// The page comparing a binary with the snapshot `old_id` of its file
/// (the file changed on disk).
pub fn snapshot_page(old_id: &str) -> Page {
    page(&Other::Snapshot(old_id.to_owned()))
}

/// Compare `key` with the build at `other`: its document comes to the
/// front.
pub fn start(session: &Entity<BinarySession>, key: BinaryKey, other: PathBuf, cx: &mut App) {
    let other = crate::workspace::dunce_canonical(&other);
    session.update(cx, |session, cx| session.navigate_page(key, page(&Other::File(other)), cx));
}

/// Compare with another build…: the file picker asks for the other build,
/// then the active binary is compared with it.
pub fn pick_other(session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) {
    let Some(path) = session.read(cx).active().map(|binary| binary.path.clone()) else {
        return;
    };
    let paths =
        cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Compare with".into()) });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(other) = paths.into_iter().next() else { return };
            let _ = cx.update(|window, cx| window.dispatch_action(Box::new(CompareWith { path, other }), cx));
        })
        .detach();
}

/// The sidebar's body while a compare document is in front: its lists
/// under the sidebar's tabs, in the binary picker's place.
pub fn sidebar(session: &Entity<BinarySession>, cx: &App) -> Option<AnyView> {
    let front = crate::pages::binary::active_document(session, cx)?;
    let doc = front.read(cx).document().view().downcast::<CompareDocument>().ok()?;
    Some(doc.read(cx).sidebar().into())
}
