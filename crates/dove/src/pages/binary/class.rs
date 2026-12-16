//! Classes (frame B5, "C++ classes and their virtual tables"): one class of
//! a binary as a document — what it inherits, its virtual tables slot by
//! slot with the function each slot points to, and where objects of it are
//! made (`read_class`).
//!
//! One document per class; [`show`] opens it.

pub mod document;
pub mod model;

use std::rc::Rc;

use gpui_kit::*;

use super::document::{DocumentId, DocumentView, Kind};
use crate::binary::session::{BinaryKey, BinarySession, Page};

pub use document::ClassDocument;

pub const KIND: Kind = Kind { name: "class", open };

/// The page of class `name` (as `list_classes` names it).
pub fn page(name: &str) -> Page {
    Page { kind: KIND.name, key: SharedString::from(name.to_owned()) }
}

fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    if id.key.is_empty() {
        return None;
    }
    let session = session.clone();
    let (binary, name) = (id.binary, id.key.clone());
    let doc = cx.new(|cx| ClassDocument::new(session, binary, name, window, cx));
    Some(Rc::new(doc))
}

/// Open class `name` of binary `key` (bring its tab forward).
pub fn show(session: &Entity<BinarySession>, key: BinaryKey, name: &str, cx: &mut App) {
    session.update(cx, |session, cx| session.navigate_page(key, page(name), cx));
}
