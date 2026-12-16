//! A binary's Overview document (frame A2): what's in the file, under the
//! breadcrumb "notepad.exe › Overview". The page opens first when a binary
//! is read.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::{Crumb, Document, DocumentId, DocumentView, Kind};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Shown, Stop},
    pages::binary::OverviewView,
};

pub const KIND: Kind = Kind { name: "overview", open };

/// The page an Overview document shows.
pub fn page() -> Page {
    Page::new(KIND.name)
}

fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let binary = id.binary;
    let session = session.clone();
    let doc = cx.new(|cx| OverviewDocument::new(session, binary, window, cx));
    Some(Rc::new(doc))
}

pub struct OverviewDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    view: Entity<OverviewView>,
    focus_handle: FocusHandle,
}

impl OverviewDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = cx.new(|cx| OverviewView::new(session.clone(), key, window, cx));
        Self { session, key, view, focus_handle: cx.focus_handle() }
    }
}

impl Focusable for OverviewDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for OverviewDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId::page(self.key, &page())
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::FileSearch
    }

    fn title(&self, _: &App) -> SharedString {
        "Overview".into()
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Overview")]
    }

    fn chip(&self, cx: &App) -> (SharedString, SharedString) {
        let name = self.session.read(cx).get(self.key).map(|binary| binary.name.clone()).unwrap_or_default();
        (name, "Overview".into())
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(page())
    }

    fn bottomless(&self, _: &App) -> bool {
        true
    }

    fn shown(&self, _: &App) -> Shown {
        Shown { binary: Some(self.key), kind: KIND.name, title: "Overview".into(), ..Shown::default() }
    }
}

impl Render for OverviewDocument {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().id("binary-overview-document").track_focus(&self.focus_handle).size_full().child(self.view.clone())
    }
}
