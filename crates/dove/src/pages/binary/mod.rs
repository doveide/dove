//! The Binary view: a compiled program, library or package read with the
//! Zword engine, laid out as a Dove dock (frames A2–A5) with the Code
//! view's sizes: the sidebar left (264), the documents' editor groups in
//! the centre, the bottom panel under them (230, [`bottom`]), and the view's
//! own agents panel right (344). The workspace builds and drives the dock
//! (`workspace/binary_layout.rs`); this module holds its parts.
//!
//! Every part reads the project's [`BinarySession`] and moves through it:
//! navigating there is a step Back undoes.
//!
//! # Documents
//!
//! The editor tabs hold documents ([`document`]): one [`DocumentPanel`] per
//! tab, the document's chrome (the breadcrumb row with the Ask chip, the
//! document's header, the contextual bar) over its body. A document is an
//! entity implementing [`document::Document`]: its id, icon, title,
//! breadcrumb, header, the stop it is at (`Stop::Place` in the code, or a
//! `Stop::Page`), what the status bar says of it, and its body as `Render`.
//!
//! To add a kind (Types, Class, Library functions, Compare, IR/SSA/HIR, a
//! package's pages…): in its own file under `document/`, implement
//! `Document`, write a `pub const KIND: document::Kind` (its name and how it
//! opens from a [`DocumentId`]), and add that `KIND` to
//! [`document::KINDS`]: one line. Open one with
//! `session.navigate_page(key, Page { kind: KIND.name, key })`; the view
//! opens the document for the session's stop (a new tab beside the one in
//! front, or the tab that has it), and Back and Forward walk the stops.
//! A place in a function opens that function's document
//! (`session.navigate`): sidebar clicks, references, `ShowInBinary` and the
//! agents' `binary_show` all go through the session.
//!
//! The documents open now: [`active_document`], [`documents`]. A
//! document's contextual bar (search hits, the last run, a patch; the
//! debugger's paused bar takes the breadcrumb's place):
//! `DocumentPanel::set_bar(Some(document::ContextBar { view, replaces_breadcrumb }))`.
//! A function document's mode: `FunctionDocument::set_mode`.
//!
//! # Bottom panel
//!
//! Fixed tabs (References, Call tree, Bytes, Output, Terminal) and
//! contextual ones: [`bottom::show_tool`] and [`bottom::close_tool`] with a
//! [`bottom::Tool`] and its view.

mod assembly;
pub mod bottom;
mod bytes;
pub mod call_tree;
pub mod class;
pub mod code;
pub mod compare;
pub mod debug;
pub mod document;
pub mod emulate;
mod flow;
pub mod goto;
pub mod graph;
pub mod home;
pub mod libraries;
pub mod menu;
pub mod output;
mod overview;
pub mod package;
pub mod patch;
mod references;
pub mod sidebar;
pub mod states;
pub mod types;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
};
use gpui_kit::*;

use crate::{
    binary::session::{BinaryKey, BinarySession, Load},
    theme::{Tokens, tokens},
};

pub use assembly::AssemblyView;
pub use bytes::BytesView;
pub use code::CodeView;
pub use document::{ContextBar, DocumentId, DocumentPanel, function::FunctionDocument};
pub use flow::FlowView;
pub use overview::OverviewView;
pub use references::ReferencesView;
pub use sidebar::BinarySidebar;

/// The sidebar's panel (drawn bare: it has its own header).
pub const PANEL_NAME: &str = "dove.page.binary";

actions!(
    binary,
    [
        /// The function in front shows as C.
        ShowCode,
        /// The function in front shows as assembly.
        ShowAssembly,
        /// The function in front shows as its graph.
        ShowGraph,
        /// The bottom panel shows the bytes at the selected address.
        ShowBytes,
        /// The binary's Overview.
        ShowOverview,
        /// The bottom panel shows References.
        ShowReferences,
        /// The bottom panel shows the Call tree.
        ShowCallTree,
        /// The bottom panel shows the engine's Output.
        ShowOutput,
        /// The bottom panel shows Flow: where a value comes from.
        ShowFlow,
    ]
);

/// The documents open in the Binary view of `session`'s project.
pub fn documents(session: &Entity<BinarySession>, cx: &App) -> Vec<Entity<DocumentPanel>> {
    session.read(cx).workspace().upgrade().map(|workspace| workspace.read(cx).binary_documents(cx)).unwrap_or_default()
}

/// The document in front in the Binary view of `session`'s project.
pub fn active_document(session: &Entity<BinarySession>, cx: &App) -> Option<Entity<DocumentPanel>> {
    session.read(cx).workspace().upgrade()?.read(cx).binary_active_document(cx)
}

/// A bookmark was just made at `address` of binary `key`: the C in front,
/// when it shows that function, asks for its note.
pub fn note_bookmark(session: &Entity<BinarySession>, key: BinaryKey, address: u64, window: &mut Window, cx: &mut App) {
    let Some(panel) = active_document(session, cx) else { return };
    let panel = panel.read(cx);
    if panel.id(cx).binary != key {
        return;
    }
    let Ok(doc) = panel.document().view().downcast::<FunctionDocument>() else { return };
    let code = doc.read(cx).code().clone();
    code.update(cx, |code, cx| code.note_bookmark(address, window, cx));
}

/// The sidebar as a panel of the view's left dock.
pub struct SidebarPanel {
    sidebar: Entity<BinarySidebar>,
    session: Entity<BinarySession>,
    focus_handle: FocusHandle,
}

impl SidebarPanel {
    pub fn new(session: Entity<BinarySession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sidebar = cx.new(|cx| BinarySidebar::new(session.clone(), window, cx));
        Self { sidebar, session, focus_handle: cx.focus_handle() }
    }

    pub fn sidebar(&self) -> &Entity<BinarySidebar> {
        &self.sidebar
    }
}

impl EventEmitter<PanelEvent> for SidebarPanel {}

impl Focusable for SidebarPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SidebarPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for SidebarPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Binary".into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Binary"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for SidebarPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let sidebar = div()
            .id("binary-sidebar-panel")
            .key_context(crate::actions::BINARY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.chrome_bg)
            .child(self.sidebar.clone());
        crate::pages::binary::debug::bind(sidebar, &self.session)
    }
}

/// An icon in its tile, a title and a line under it, centred: what a part
/// of the view shows with nothing to show yet.
pub(crate) fn empty_state(
    id: impl Into<ElementId>,
    icon: IconName,
    title: SharedString,
    detail: SharedString,
    t: &Tokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .px(px(20.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded(px(12.))
                .bg(t.veil(0x0f))
                .child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary)),
        )
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
        .child(div().max_w(px(320.)).text_center().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(detail))
}

/// What a part shows while the active binary has nothing to fetch with:
/// none open, opening, or failed to open. `None` once it is ready.
pub(crate) fn binary_state(id: impl Into<ElementId>, session: &Entity<BinarySession>, t: &Tokens, cx: &App) -> Option<Stateful<Div>> {
    let session = session.read(cx);
    let Some(binary) = session.active() else {
        let palette = crate::palette::keys_for(&crate::actions::CommandPalette, cx)
            .map_or_else(|| "the command palette".to_owned(), |keys| keys.to_string());
        return Some(empty_state(
            id,
            IconName::Binary,
            "No binary open".into(),
            format!("Open a program or library from Files or {palette}.").into(),
            t,
        ));
    };
    match &binary.load {
        Load::Ready => None,
        Load::Opening => Some(empty_state(
            id,
            IconName::Binary,
            format!("Opening {}…", binary.name).into(),
            "Dove is reading the file. Nothing in it runs.".into(),
            t,
        )),
        Load::Failed(message) => {
            Some(empty_state(id, IconName::TriangleAlert, format!("{} couldn't be opened", binary.name).into(), message.clone(), t))
        }
    }
}
