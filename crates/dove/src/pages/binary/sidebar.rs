//! The Binary view's sidebar ("Sidebar · Binary"): the tabs Functions,
//! Strings, Types and Search, the active binary's picker (its menu lists
//! the open binaries, Open a file… and Close), then the tab. Every tab
//! fetches with the active binary's client, keeps what it read per binary,
//! says how complete the engine's answer is, and moves through the
//! session: a click navigates there (one step Back undoes).

mod asm;
mod contents;
pub(crate) mod dropdown;
mod fetch;
mod functions;
mod hitbar;
mod paged;
pub(crate) mod parts;
mod reading;
mod search;
mod strings;
mod types;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use dove_binary::wire::search::SearchKind;

use self::{dropdown::Item, functions::FunctionsTab, search::SearchTab, strings::StringsTab, types::TypesTab};
use crate::{
    binary::{
        FindBytes, FindConstant, GoToFunction,
        analysis::Analysis,
        session::{BinarySession, Load, OpenBinary},
    },
    kit::Control as _,
    theme::{Tokens, tokens},
};

/// The sidebar's tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarTab {
    #[default]
    Functions,
    Strings,
    Types,
    Search,
}

impl SidebarTab {
    pub const ALL: [SidebarTab; 4] = [SidebarTab::Functions, SidebarTab::Strings, SidebarTab::Types, SidebarTab::Search];

    pub fn label(self) -> &'static str {
        match self {
            SidebarTab::Functions => "Functions",
            SidebarTab::Strings => "Strings",
            SidebarTab::Types => "Types",
            SidebarTab::Search => "Search",
        }
    }
}

/// Search the file for these bytes (A4's Bytes inspector, "Find these
/// bytes"): the Search tab in Bytes mode with `hex` in the field.
#[derive(Action, Clone, PartialEq, Eq, serde::Deserialize)]
#[action(namespace = dove, no_json)]
pub struct FindBytesFor {
    pub hex: String,
}

pub struct BinarySidebar {
    session: Entity<BinarySession>,
    analysis: Entity<Analysis>,
    tab: SidebarTab,
    functions: Entity<FunctionsTab>,
    strings: Entity<StringsTab>,
    types: Entity<TypesTab>,
    search: Entity<SearchTab>,
    menu: dropdown::Open,
    /// The compare document's sidebar, while one is in front (C1).
    compare: Option<AnyView>,
    _subscriptions: Vec<Subscription>,
}

impl BinarySidebar {
    pub fn new(session: Entity<BinarySession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let analysis = Analysis::of(&session, cx);
        let strings = cx.new(|cx| StringsTab::new(session.clone(), window, cx));
        let subscriptions = vec![cx.observe(&session, |_, _, cx| cx.notify()), cx.observe(&analysis, |_, _, cx| cx.notify())];
        Self {
            functions: cx.new(|cx| FunctionsTab::new(session.clone(), analysis.clone(), window, cx)),
            strings,
            types: cx.new(|cx| TypesTab::new(session.clone(), window, cx)),
            search: cx.new(|cx| SearchTab::new(session.clone(), window, cx)),
            session,
            analysis,
            tab: SidebarTab::default(),
            menu: None,
            compare: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn show_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    /// Go to function… : the function filter, with the keys.
    pub fn go_to_function(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(SidebarTab::Functions, cx);
        self.functions.update(cx, |functions, cx| functions.focus_filter(window, cx));
    }

    /// Search the file for `hex` bytes (the Bytes inspector's Find these
    /// bytes).
    pub fn find_bytes_for(&mut self, hex: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(SidebarTab::Search, cx);
        self.search.update(cx, |search, cx| search.search_for(SearchKind::Bytes, hex, window, cx));
    }

    /// Find a constant… / Find bytes…: Search in that mode, with the keys.
    pub fn find(&mut self, kind: SearchKind, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(SidebarTab::Search, cx);
        self.search.update(cx, |search, cx| search.find(kind, window, cx));
    }

    /// The tabs: 40px, 8px in, a 23px pill per tab, the shown one filled.
    fn render_header(&self, shown: SidebarTab, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .flex_none()
            .w_full()
            .h(px(40.))
            .px(px(8.))
            .id("binary-sidebar-header")
            .role(accesskit::Role::TabList)
            .aria_label("Binary")
            .gap(px(2.))
            .children(SidebarTab::ALL.into_iter().map(|tab| {
                let selected = shown == tab;
                div()
                    .id(("binary-sidebar-tab", tab as usize))
                    .flex_none()
                    .py(px(4.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .line_height(px(15.))
                    .when(selected, |this| this.bg(t.veil(0x17)).font_weight(FontWeight::MEDIUM).text_color(t.text))
                    .when(!selected, |this| this.text_color(t.text_secondary).hover(|this| this.bg(t.veil(0x0a))))
                    .control(accesskit::Role::Tab, tab.label(), t)
                    .aria_selected(selected)
                    .child(tab.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.show_tab(tab, cx)))
            }))
    }

    /// The active binary: its file-type icon, name and facts ("PE · x64";
    /// with its size while it is being read); a click opens its menu.
    fn render_picker(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let session = self.session.read(cx);
        let binary = session.active()?;
        let reading = self.analysis.read(cx).run(binary.key).is_some_and(|run| run.phase.is_active());
        // A package reads as its kind and size ("APK · 9.8 MB").
        let facts = match super::package::contents_if_open(&self.session, binary.key, cx) {
            Some(contents) => {
                let kind = contents.read(cx).kind_label();
                Some(match binary.facts.as_ref().and_then(|facts| facts.size) {
                    Some(size) => format!("{kind} · {}", dove_binary::wire::units::size_label(size)),
                    None => kind.to_owned(),
                })
            }
            None => facts_text(binary, reading),
        };
        let name = binary.name.clone();
        let icon = crate::panes::file_icon(&binary.path, t.text_muted, t).flex_none().size(px(14.));
        Some(
            div().flex_none().w_full().px(px(6.)).child(
                h_flex()
                    .id("binary-picker")
                    .control(accesskit::Role::Button, format!("Binary {name}"), t)
                    .h(px(30.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(7.))
                    .bg(t.veil(0x0d))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x12)))
                    .child(icon)
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(name),
                    )
                    .children(facts.map(|facts| {
                        div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).whitespace_nowrap().child(facts)
                    }))
                    .child(div().flex_1())
                    .child(
                        gpui_kit::component::Icon::new(gpui_kit::assets::IconName::ChevronsUpDown)
                            .flex_none()
                            .size(px(13.))
                            .text_color(t.text_muted),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| this.open_picker(event.position, window, cx)),
                    ),
            ),
        )
    }

    /// The picker's menu: the open binaries (the active one checked), then
    /// Open a file… and Close.
    fn open_picker(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let Some(active) = session.active() else {
            return;
        };
        let active_key = active.key;
        let active_name = active.name.clone();
        let mut items: Vec<Item> = session
            .binaries()
            .iter()
            .map(|binary| {
                let key = binary.key;
                let detail: Option<SharedString> = match &binary.load {
                    Load::Opening => Some("opening".into()),
                    Load::Failed(_) => Some("couldn't open".into()),
                    Load::Ready => facts_text(binary, false).map(Into::into),
                };
                let session = self.session.downgrade();
                let item = Item::new(binary.name.clone()).checked(key == active_key).on_select(move |_, cx| {
                    let _ = session.update(cx, |session, cx| session.activate(key, cx));
                });
                match detail {
                    Some(detail) => item.count(detail),
                    None => item,
                }
            })
            .collect();
        let open = {
            let session = self.session.downgrade();
            Item::new("Open a file…").on_select(move |window, cx| {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Open".into()),
                });
                let session = session.clone();
                window
                    .spawn(cx, async move |cx| {
                        let Ok(Ok(Some(paths))) = paths.await else { return };
                        let Some(path) = paths.into_iter().next() else { return };
                        let _ = session.update(cx, |session, cx| session.open(path, cx));
                    })
                    .detach();
            })
        };
        let close = {
            let session = self.session.downgrade();
            Item::new(format!("Close {active_name}")).on_select(move |_, cx| {
                let _ = session.update(cx, |session, cx| session.close(active_key, cx));
            })
        };
        items.extend([Item::Separator, open, close]);
        let below = point(position.x, position.y + px(8.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 252., below, window, cx));
        cx.notify();
    }
}

/// A binary's facts for its picker: "PE · x64", with its size while it is
/// being read ("PE · x64 · 7.8 MB").
fn facts_text(binary: &OpenBinary, with_size: bool) -> Option<String> {
    let facts = binary.facts.as_ref()?;
    let mut parts = vec![facts.format.to_string()];
    if !facts.architecture.is_empty() {
        parts.push(facts.architecture.to_string());
    }
    if with_size && let Some(size) = facts.size {
        parts.push(dove_binary::wire::units::size_label(size));
    }
    Some(parts.join(" · "))
}

impl Render for BinarySidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // A compare document in front (C1): its pair, counts and lists fill
        // the Functions tab in place of the picker. The dock that holds this
        // sidebar is drawing now, so which document is in front is read
        // after this frame.
        cx.defer_in(window, |this, _, cx| {
            let compare = super::compare::sidebar(&this.session, cx);
            if compare.as_ref().map(AnyView::entity_id) != this.compare.as_ref().map(AnyView::entity_id) {
                this.compare = compare;
                cx.notify();
            }
        });
        let compare = self.compare.clone();
        let tab = if compare.is_some() { SidebarTab::Functions } else { self.tab };
        let header = self.render_header(tab, &t, cx);
        let picker = if compare.is_some() { None } else { self.render_picker(&t, cx) };
        let body: AnyElement = match (compare, super::binary_state("binary-sidebar-state", &self.session, &t, cx)) {
            (Some(compare), _) => compare.into_any_element(),
            (None, Some(state)) => state.into_any_element(),
            (None, None) => match self.tab {
                SidebarTab::Functions => self.functions.clone().into_any_element(),
                SidebarTab::Strings => self.strings.clone().into_any_element(),
                SidebarTab::Types => self.types.clone().into_any_element(),
                SidebarTab::Search => self.search.clone().into_any_element(),
            },
        };
        let menu = self.menu.as_ref().map(|(menu, _)| dropdown::overlay(menu, cx));
        v_flex()
            .id("binary-sidebar")
            .role(accesskit::Role::Navigation)
            .aria_label("Binary sidebar")
            .on_action(cx.listener(|this, _: &GoToFunction, window, cx| this.go_to_function(window, cx)))
            .on_action(cx.listener(|this, _: &FindConstant, window, cx| this.find(SearchKind::Constants, window, cx)))
            .on_action(cx.listener(|this, _: &FindBytes, window, cx| this.find(SearchKind::Bytes, window, cx)))
            .on_action(cx.listener(|this, action: &FindBytesFor, window, cx| this.find_bytes_for(&action.hex, window, cx)))
            .size_full()
            .bg(t.chrome_bg)
            .font_family(t.ui_font.clone())
            .child(header)
            .children(picker)
            .child(div().flex_1().min_h_0().w_full().child(body))
            .children(menu)
    }
}
