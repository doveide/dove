//! Library functions (frame C5, "Name library functions, bring names in or
//! out"): one document per binary that matches its functions with the
//! static libraries of the toolchains on this computer and names the ones
//! you check, beside the ways names come in (IDA, Ghidra, a list, debug
//! info) and go out (IDA, Ghidra, a list).
//!
//! [`show`] opens it (Ctrl K's "Name library functions", the Overview's
//! button); [`Libraries`] holds the runs and says which functions were named
//! from a library ([`Libraries::library_name`], for the sidebar).

pub mod document;
pub mod model;
pub mod state;

use std::rc::Rc;

use gpui_kit::*;

use super::document::{DocumentId, DocumentView, Kind};
use crate::binary::session::{BinaryKey, BinarySession, Page};

pub use document::LibrariesDocument;
pub use state::Libraries;

pub const KIND: Kind = Kind { name: "libraries", open };

/// The page the Library functions document of a binary shows.
pub fn page() -> Page {
    Page::new(KIND.name)
}

fn open(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let session = session.clone();
    let binary = id.binary;
    let doc = cx.new(|cx| LibrariesDocument::new(session, binary, cx));
    Some(Rc::new(doc))
}

/// Open the Library functions document of binary `key` (bring its tab
/// forward); matching starts unless it ran already.
pub fn show(session: &Entity<BinarySession>, key: BinaryKey, cx: &mut App) {
    session.update(cx, |session, cx| session.navigate_page(key, page(), cx));
    Libraries::of(session, cx).update(cx, |libraries, cx| libraries.start(key, false, cx));
}

/// Ctrl K's "Name library functions": the document of the active binary.
pub fn show_active(session: &Entity<BinarySession>, cx: &mut App) {
    if let Some(key) = session.read(cx).active_key() {
        show(session, key, cx);
    }
}

/// Ctrl K's "Load debug info…": pick a PDB or DWARF file for the active
/// binary and load it.
pub fn load_debug_info(session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) {
    let Some(key) = session.read(cx).active_key() else {
        return;
    };
    let libraries = Libraries::of(session, cx);
    document::load_debug_info_for(&libraries, key, window, cx);
}
