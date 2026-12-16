//! Types (frame B4, "Types: write C, see the code read better"): a
//! binary's own C declarations in an editor, checked as you type
//! (`define_types` with `check`: errors in the text, each definition's
//! layout for the binary's ABI beside it) and saved with the analysis; a
//! type applied to a function, a parameter or a global (`apply_type`); and
//! the bottom panel's Preview: how a function reads with the types against
//! without them (`decompile` with `types: false` and `types: true`), with
//! Undo of the last apply.
//!
//! One document per binary. [`show`] opens it, the caret on a type.

mod apply;
pub mod document;
pub mod model;
mod preview;

use std::rc::Rc;
use std::time::Duration;

use dove_binary::{Client, wire::common::reply_message};
use gpui_kit::*;
use serde_json::Value;

use super::document::{DocumentId, DocumentView, Kind};
use crate::binary::session::{BinaryKey, BinarySession, Page};

pub use document::TypesDocument;

pub const KIND: Kind = Kind { name: "types", open };

/// The page the Types document of a binary shows.
pub fn page() -> Page {
    Page::new(KIND.name)
}

fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let session = session.clone();
    let binary = id.binary;
    let doc = cx.new(|cx| TypesDocument::new(session, binary, window, cx));
    Some(Rc::new(doc))
}

/// Open the Types document of binary `key` (bring its tab forward), with
/// the caret on definition `name` when given.
pub fn show(session: &Entity<BinarySession>, key: BinaryKey, name: Option<String>, window: &mut Window, cx: &mut App) {
    session.update(cx, |session, cx| session.navigate_page(key, page(), cx));
    let session = session.clone();
    // The view opens the document as it hears of the navigation.
    window.defer(cx, move |window, cx| {
        let Some(doc) = document_of(&session, key, cx) else {
            return;
        };
        doc.update(cx, |doc, cx| doc.reveal(name, window, cx));
    });
}

/// Call `tool` until the engine answers. The type tools answer in their own
/// words (`checked`, `applied`, `rejected`; `not_found` for an empty store),
/// all of them answers here; only a failure, an unsupported request or a
/// broken connection is an error. While the engine prepares or is busy the
/// call is repeated.
pub(super) async fn ask(client: &Client, tool: &str, arguments: Value, executor: &BackgroundExecutor) -> Result<Value, SharedString> {
    let mut wait = Duration::from_millis(250);
    loop {
        let reply = client
            .call(tool, arguments.clone())
            .await
            .map_err(|error| SharedString::from(dove_binary::wire::text::document(&error.message())))?;
        match reply["status"].as_str() {
            Some("preparing" | "busy") => {
                let after = reply["retry_after_ms"].as_u64().map_or(wait, Duration::from_millis);
                executor.timer(after.min(Duration::from_secs(1))).await;
                wait = (wait * 2).min(Duration::from_secs(1));
            }
            Some("failed" | "unsupported") => return Err(reply_message(&reply, &format!("{tool} failed.")).into()),
            _ => return Ok(reply),
        }
    }
}

/// The open Types document of binary `key`.
pub fn document_of(session: &Entity<BinarySession>, key: BinaryKey, cx: &App) -> Option<Entity<TypesDocument>> {
    super::documents(session, cx).into_iter().find_map(|panel| {
        let panel = panel.read(cx);
        let id = panel.id(cx);
        (id.binary == key && id.kind == KIND.name).then(|| panel.document().view().downcast::<TypesDocument>().ok()).flatten()
    })
}
