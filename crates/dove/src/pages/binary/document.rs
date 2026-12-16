//! Binary documents: what the Binary view's editor tabs hold. See the
//! module documentation of `pages::binary` for how a kind is added.
//!
//! A [`DocumentPanel`] is one tab: the document's chrome (the breadcrumb
//! row with the Ask chip, the document's own header, the contextual bar)
//! over the document's body. The document itself is an entity of a type
//! that implements [`Document`]; [`DocumentView`] is the same, type-erased,
//! so one panel type holds every kind.

pub mod diagnostics;
pub mod function;
pub mod ir;
pub mod overview;

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Place, Shown, Stop},
    theme::{Tokens, tokens, with_alpha},
};

pub const PANEL_NAME: &str = "dove.binary.document";

/// Which document a tab shows: opening the same one again brings its tab
/// forward instead of a second tab.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DocumentId {
    pub binary: BinaryKey,
    /// The kind's name ([`Kind::name`]).
    pub kind: &'static str,
    /// What tells two documents of the kind apart in a binary (a
    /// function's start in hex; empty for a binary's one Overview).
    pub key: SharedString,
}

impl DocumentId {
    pub fn function(binary: BinaryKey, address: u64) -> Self {
        Self { binary, kind: function::KIND.name, key: dove_binary::wire::hex(address).into() }
    }

    pub fn page(binary: BinaryKey, page: &Page) -> Self {
        Self { binary, kind: page.kind, key: page.key.clone() }
    }

    /// The document that shows `stop`: a function's for a place in one, the
    /// page's for a page. A place outside every function has none (Bytes
    /// shows it).
    pub fn of_stop(binary: BinaryKey, stop: &Stop) -> Option<Self> {
        match stop {
            Stop::Place(Place { function: Some(address), .. }) => Some(Self::function(binary, *address)),
            Stop::Place(_) => None,
            Stop::Page(page) => Some(Self::page(binary, page)),
        }
    }

    /// A function document's start.
    pub fn function_address(&self) -> Option<u64> {
        (self.kind == function::KIND.name).then(|| dove_binary::wire::parse_address(&serde_json::json!(self.key.as_ref())))?
    }
}

/// One step of the breadcrumb after the binary's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crumb {
    pub text: SharedString,
    /// An address, in the code font.
    pub mono: bool,
}

impl Crumb {
    pub fn text(text: impl Into<SharedString>) -> Self {
        Self { text: text.into(), mono: false }
    }

    pub fn mono(text: impl Into<SharedString>) -> Self {
        Self { text: text.into(), mono: true }
    }
}

/// A kind of document, implemented by an entity in the kind's own file.
/// Its `Render` draws the body under the chrome.
pub trait Document: Render + Focusable + Sized + 'static {
    fn id(&self, cx: &App) -> DocumentId;
    /// The tab's lucide icon.
    fn icon(&self, cx: &App) -> IconName;
    /// The tab's name, as it is now (a function's saved name once it has one).
    fn title(&self, cx: &App) -> SharedString;
    /// The breadcrumb after the binary's name, the document's place last.
    fn crumbs(&self, cx: &App) -> Vec<Crumb>;
    /// Whether the breadcrumb row shows (a function's Graph hides it).
    fn breadcrumb(&self, _: &App) -> bool {
        true
    }
    /// The Ask chip's words ("Ask about this function"), when it has one.
    fn ask(&self, _: &App) -> Option<SharedString> {
        None
    }
    /// The chip was pressed.
    fn ask_pressed(&mut self, _: &mut Window, _: &mut Context<Self>) {}
    /// Where the user is in it, for the session (Back and Forward).
    fn stop(&self, cx: &App) -> Stop;
    /// What the status bar and automation say of it while it is in front.
    fn shown(&self, cx: &App) -> Shown;
    /// The rows the chrome draws between the breadcrumb and the body (a
    /// function's header).
    fn header(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<AnyElement> {
        None
    }
    /// An agent changed what it shows and you haven't kept it: the tab's
    /// pink pencil.
    fn changed(&self, _: &App) -> bool {
        false
    }
    /// A second view of it for a split beside its group (Split), or none
    /// when it doesn't split.
    fn split(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Entity<Self>> {
        None
    }
    /// Controls the editor tab bar draws left of ⋯ while it is the shown
    /// tab (Compare's "Side by side | Inline").
    fn bar_tools(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<AnyElement> {
        None
    }
    /// The editor group's ⋯ menu while it is the shown tab, in place of
    /// the group's own (a function's, state 22).
    fn menu(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Vec<crate::kit::MenuItem>> {
        None
    }
    /// Its tab's name is code (a C++ class's, frame B5): in the code font.
    fn mono_title(&self, _: &App) -> bool {
        false
    }
    /// It spans the view: while it is in front, the bottom panel and the
    /// agents panel are put away (Compare, frame C1).
    fn wide(&self, _: &App) -> bool {
        false
    }
    /// It fills its editor group: while it is in front, the bottom panel is
    /// put away and the agents panel stays (Library functions, frame C5).
    fn bottomless(&self, _: &App) -> bool {
        false
    }
    /// Bottom tabs that don't apply while it is in front (an Android
    /// method has no Call tree or Bytes, frame D1).
    fn hides_tools(&self, _: &App) -> &'static [super::bottom::Tool] {
        &[]
    }
    /// The agents composer's chip while it is in front: what it shows and
    /// where in it (`wil::ResultException`; `notepad.exe`, "Overview").
    fn chip(&self, cx: &App) -> (SharedString, SharedString) {
        (self.title(cx), SharedString::default())
    }
}

/// [`Document`], type-erased: what a [`DocumentPanel`] holds.
pub trait DocumentView {
    fn id(&self, cx: &App) -> DocumentId;
    fn icon(&self, cx: &App) -> IconName;
    fn title(&self, cx: &App) -> SharedString;
    fn crumbs(&self, cx: &App) -> Vec<Crumb>;
    fn breadcrumb(&self, cx: &App) -> bool;
    fn ask(&self, cx: &App) -> Option<SharedString>;
    fn ask_pressed(&self, window: &mut Window, cx: &mut App);
    fn stop(&self, cx: &App) -> Stop;
    fn shown(&self, cx: &App) -> Shown;
    fn header(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement>;
    fn changed(&self, cx: &App) -> bool;
    fn split(&self, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>>;
    fn bar_tools(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement>;
    fn menu(&self, window: &mut Window, cx: &mut App) -> Option<Vec<crate::kit::MenuItem>>;
    fn wide(&self, cx: &App) -> bool;
    fn mono_title(&self, cx: &App) -> bool;
    fn bottomless(&self, cx: &App) -> bool;
    fn hides_tools(&self, cx: &App) -> &'static [super::bottom::Tool];
    fn chip(&self, cx: &App) -> (SharedString, SharedString);
    fn view(&self) -> AnyView;
    fn focus_handle(&self, cx: &App) -> FocusHandle;
    /// The panel redraws when the document does.
    fn observe(&self, cx: &mut Context<DocumentPanel>) -> Subscription;
}

impl<T: Document> DocumentView for Entity<T> {
    fn id(&self, cx: &App) -> DocumentId {
        self.read(cx).id(cx)
    }
    fn icon(&self, cx: &App) -> IconName {
        self.read(cx).icon(cx)
    }
    fn title(&self, cx: &App) -> SharedString {
        self.read(cx).title(cx)
    }
    fn crumbs(&self, cx: &App) -> Vec<Crumb> {
        self.read(cx).crumbs(cx)
    }
    fn breadcrumb(&self, cx: &App) -> bool {
        self.read(cx).breadcrumb(cx)
    }
    fn ask(&self, cx: &App) -> Option<SharedString> {
        self.read(cx).ask(cx)
    }
    fn ask_pressed(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |doc, cx| doc.ask_pressed(window, cx));
    }
    fn stop(&self, cx: &App) -> Stop {
        self.read(cx).stop(cx)
    }
    fn shown(&self, cx: &App) -> Shown {
        self.read(cx).shown(cx)
    }
    fn header(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        self.update(cx, |doc, cx| doc.header(window, cx))
    }
    fn changed(&self, cx: &App) -> bool {
        self.read(cx).changed(cx)
    }
    fn split(&self, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
        let copy = self.update(cx, |doc, cx| doc.split(window, cx))?;
        Some(Rc::new(copy))
    }
    fn bar_tools(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        self.update(cx, |doc, cx| doc.bar_tools(window, cx))
    }
    fn menu(&self, window: &mut Window, cx: &mut App) -> Option<Vec<crate::kit::MenuItem>> {
        self.update(cx, |doc, cx| doc.menu(window, cx))
    }
    fn wide(&self, cx: &App) -> bool {
        self.read(cx).wide(cx)
    }
    fn mono_title(&self, cx: &App) -> bool {
        self.read(cx).mono_title(cx)
    }
    fn bottomless(&self, cx: &App) -> bool {
        self.read(cx).bottomless(cx)
    }
    fn hides_tools(&self, cx: &App) -> &'static [super::bottom::Tool] {
        self.read(cx).hides_tools(cx)
    }
    fn chip(&self, cx: &App) -> (SharedString, SharedString) {
        self.read(cx).chip(cx)
    }
    fn view(&self) -> AnyView {
        self.clone().into()
    }
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }
    fn observe(&self, cx: &mut Context<DocumentPanel>) -> Subscription {
        cx.observe(self, |_, _, cx| cx.notify())
    }
}

/// A kind of document, as the shell knows it: its name and how to open
/// one again from its id (Back to a closed tab, a navigation).
pub struct Kind {
    pub name: &'static str,
    pub open: fn(&DocumentId, &Entity<BinarySession>, &mut Window, &mut App) -> Option<Rc<dyn DocumentView>>,
}

/// Every kind of document. A new kind: its file under `document/`, a
/// `Kind` there, and one line here.
pub const KINDS: &[Kind] = &[
    function::KIND,
    overview::KIND,
    super::types::KIND,
    super::class::KIND,
    super::compare::KIND,
    super::libraries::KIND,
    ir::KIND,
    diagnostics::KIND,
    super::package::overview::KIND,
    super::package::method::KIND,
    super::package::kernel::KIND,
    super::package::locked::KIND,
    super::package::firmware::KIND,
    super::package::methods::LIST,
    super::package::methods::METHOD,
];

/// Open document `id` in a new panel, or none when no kind opens it.
pub fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Entity<DocumentPanel>> {
    let kind = KINDS.iter().find(|kind| kind.name == id.kind)?;
    let doc = (kind.open)(id, session, window, cx)?;
    Some(cx.new(|cx| DocumentPanel::new(doc, session.clone(), cx)))
}

/// The controls the editor tab bar draws for the pane `view` when it is a
/// document that has some.
pub fn bar_tools(view: &AnyView, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let doc = view.clone().downcast::<DocumentPanel>().ok()?.read(cx).doc.clone();
    doc.bar_tools(window, cx)
}

/// The ⋯ menu of the pane `view` when it is a document that has its own.
pub fn menu(view: &AnyView, window: &mut Window, cx: &mut App) -> Option<Vec<crate::kit::MenuItem>> {
    let doc = view.clone().downcast::<DocumentPanel>().ok()?.read(cx).doc.clone();
    doc.menu(window, cx)
}

/// Whether the pane `view` is a document that splits (a function's);
/// `None` when it is no document.
pub fn splits(view: &AnyView, cx: &App) -> Option<bool> {
    let panel = view.clone().downcast::<DocumentPanel>().ok()?;
    Some(panel.read(cx).id(cx).kind == function::KIND.name)
}

/// What a document shows between its header and its body: search hits,
/// the last run, a patch; the debugger's paused bar replaces the
/// breadcrumb row (frame C3).
#[derive(Clone)]
pub struct ContextBar {
    pub view: AnyView,
    pub replaces_breadcrumb: bool,
}

/// One tab of the Binary view's editor: a document in its chrome.
pub struct DocumentPanel {
    doc: Rc<dyn DocumentView>,
    session: Entity<BinarySession>,
    bar: Option<ContextBar>,
    /// Shown in its group (its tab's icon is lit).
    active: bool,
    _subscriptions: Vec<Subscription>,
}

impl DocumentPanel {
    pub fn new(doc: Rc<dyn DocumentView>, session: Entity<BinarySession>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![doc.observe(cx), cx.observe(&session, |_, _, cx| cx.notify())];
        Self { doc, session, bar: None, active: false, _subscriptions: subscriptions }
    }

    pub fn document(&self) -> &Rc<dyn DocumentView> {
        &self.doc
    }

    pub fn id(&self, cx: &App) -> DocumentId {
        self.doc.id(cx)
    }

    /// The contextual bar, or none.
    pub fn bar(&self) -> Option<&ContextBar> {
        self.bar.as_ref()
    }

    /// Show `bar` between the header and the body (or in the breadcrumb's
    /// place), or take it away with `None`.
    pub fn set_bar(&mut self, bar: Option<ContextBar>, cx: &mut Context<Self>) {
        self.bar = bar;
        cx.notify();
    }

    fn render_breadcrumb(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let binary = self.session.read(cx).get(self.doc.id(cx).binary).map(|binary| binary.name.clone()).unwrap_or_default();
        let mut crumbs = vec![Crumb::text(binary)];
        crumbs.extend(self.doc.crumbs(cx));
        let last = crumbs.len() - 1;
        let mut row = h_flex().flex_none().w_full().h(px(28.)).gap(px(6.)).pl(px(16.)).pr(px(14.));
        for (ix, crumb) in crumbs.into_iter().enumerate() {
            if ix > 0 {
                row = row.child(Icon::new(IconName::ChevronRight).size(px(9.6)).text_color(t.text_faint));
            }
            // The place is the text's colour, what holds it a step dimmer.
            let color = match last - ix {
                0 => t.text,
                1 => t.text_secondary,
                _ => t.text_muted,
            };
            row = row.child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(color)
                    .when(crumb.mono, |text| text.font_family(t.mono_font.clone()))
                    .child(crumb.text),
            );
        }
        row = row.child(div().flex_1());
        if let Some(ask) = self.doc.ask(cx) {
            let doc = self.doc.clone();
            row = row.child(
                h_flex()
                    .id("binary-ask-chip")
                    .flex_none()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(with_alpha(t.purple, 0x59))
                    .cursor_pointer()
                    .hover(|chip| chip.bg(with_alpha(t.purple, 0x14)))
                    .role(accesskit::Role::Button)
                    .aria_label(ask.clone())
                    .child(Icon::new(IconName::Sparkles).size(px(11.27)).text_color(t.purple))
                    .child(div().text_size(px(11.5)).text_color(t.purple).child(ask))
                    .on_click(move |_, window, cx| doc.ask_pressed(window, cx)),
            );
        }
        row
    }
}

impl EventEmitter<PanelEvent> for DocumentPanel {}

impl Focusable for DocumentPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.doc.focus_handle(cx)
    }
}

impl BasePanel for DocumentPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            cx.notify();
        }
    }
}

impl Panel for DocumentPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.doc.title(cx))
    }

    /// The tab: the kind's icon, the name and, when an agent changed it
    /// and you haven't kept that, the pink pencil (frame A3).
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let icon = Icon::new(self.doc.icon(cx)).size(px(14.)).text_color(if self.active { t.text_secondary } else { t.text_muted });
        h_flex()
            .gap(px(7.))
            .child(div().flex().flex_none().items_center().justify_center().size(px(14.)).child(icon))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .when(self.doc.mono_title(cx), |name| name.font_family(t.mono_font.clone()))
                    .child(self.doc.title(cx)),
            )
            .when(self.doc.changed(cx), |tab| tab.child(Icon::new(IconName::Pencil).size(px(11.27)).text_color(t.pink)))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for DocumentPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let bar = self.bar.clone();
        let breadcrumb = match &bar {
            Some(bar) if bar.replaces_breadcrumb => Some(bar.view.clone().into_any_element()),
            _ => self.doc.breadcrumb(cx).then(|| self.render_breadcrumb(&t, cx).into_any_element()),
        };
        let header = self.doc.header(window, cx);
        let under = bar.filter(|bar| !bar.replaces_breadcrumb).map(|bar| bar.view);
        let document = v_flex()
            .id("binary-document")
            .key_context("DoveBinary BinaryDocument")
            .size_full()
            .children(breadcrumb)
            .children(header)
            .children(under)
            .child(div().flex_1().min_h_0().w_full().child(self.doc.view()));
        crate::pages::binary::debug::bind(document, &self.session)
    }
}

/// Where opening a document lands, among the open ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing<P> {
    /// Its tab, brought forward.
    Tab(P),
    /// A new tab in the group in front.
    New,
}

/// Where opening `id` lands among `open` documents (panel, id, group): its
/// tab in the group in front, else its tab used most lately (`recent`,
/// latest last), else a new tab.
pub fn landing<P: Copy + PartialEq, G: Copy + PartialEq>(
    id: &DocumentId,
    open: &[(P, DocumentId, G)],
    front: Option<G>,
    recent: &[P],
) -> Landing<P> {
    let tabs: Vec<&(P, DocumentId, G)> = open.iter().filter(|(_, open, _)| open == id).collect();
    if let Some((panel, _, _)) = tabs.iter().find(|(_, _, group)| Some(*group) == front) {
        return Landing::Tab(*panel);
    }
    let latest = recent.iter().rev().find(|panel| tabs.iter().any(|(open, _, _)| open == *panel));
    match latest.or_else(|| tabs.first().map(|(panel, _, _)| panel)) {
        Some(panel) => Landing::Tab(*panel),
        None => Landing::New,
    }
}

/// The documents of a binary that closed, to close with it.
pub fn of_binary<P: Copy, G>(binary: BinaryKey, open: &[(P, DocumentId, G)]) -> Vec<P> {
    open.iter().filter(|(_, id, _)| id.binary == binary).map(|(panel, _, _)| *panel).collect()
}

/// Note that `panel` came to the front: it goes last in `recent`, which
/// keeps only `open` panels.
pub fn touched<P: Copy + PartialEq>(recent: &mut Vec<P>, panel: P, open: &[P]) {
    recent.retain(|other| *other != panel && open.contains(other));
    recent.push(panel);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn f(binary: BinaryKey, address: u64) -> DocumentId {
        DocumentId::function(binary, address)
    }

    #[test]
    fn a_stop_names_its_document() {
        let place = |function| Stop::Place(Place { function, address: Some(0x14), name: None });
        assert_eq!(DocumentId::of_stop(1, &place(Some(0x10))), Some(f(1, 0x10)));
        assert_eq!(DocumentId::of_stop(1, &place(None)), None, "data outside a function has no document");
        let overview = DocumentId::of_stop(2, &Stop::Page(Page::new("overview"))).unwrap();
        assert_eq!((overview.binary, overview.kind, overview.key.as_ref()), (2, "overview", ""));
        assert_eq!(f(1, 0x10001a10).function_address(), Some(0x10001a10));
        assert_eq!(overview.function_address(), None);
    }

    #[test]
    fn opening_brings_the_tab_in_front_forward_else_the_latest_else_a_new_one() {
        // Panels 1 and 2 show the same function in two groups (a split).
        let open = [(1, f(1, 0x10), 'a'), (2, f(1, 0x10), 'b'), (3, f(1, 0x20), 'a')];
        assert_eq!(landing(&f(1, 0x10), &open, Some('b'), &[]), Landing::Tab(2), "the group in front has it");
        assert_eq!(landing(&f(1, 0x20), &open, Some('b'), &[]), Landing::Tab(3), "another group has it");
        assert_eq!(landing(&f(1, 0x10), &open, Some('c'), &[2, 1]), Landing::Tab(1), "the one used last");
        assert_eq!(landing(&f(1, 0x30), &open, Some('a'), &[1, 2, 3]), Landing::New);
        assert_eq!(landing(&f(2, 0x10), &open, Some('a'), &[]), Landing::New, "another binary's function is another document");
    }

    #[test]
    fn closing_a_binary_closes_its_documents_and_recent_follows_the_tabs() {
        let open = [(1, f(1, 0x10), ()), (2, f(2, 0x10), ()), (3, DocumentId::page(1, &Page::new("overview")), ())];
        assert_eq!(of_binary(1, &open), [1, 3]);
        let mut recent = vec![1, 2, 3];
        touched(&mut recent, 1, &[1, 2, 3]);
        assert_eq!(recent, [2, 3, 1]);
        touched(&mut recent, 2, &[1, 2]);
        assert_eq!(recent, [1, 2], "a closed tab leaves the list");
    }
}
