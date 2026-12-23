//! The Code view's left sidebar ("Dove IDE · Code view", "Sidebar ·
//! Search", "Sidebar · Outline"): one panel with the tabs Files, Search and
//! Outline in its header and, on Files, a + that makes a new file. It draws
//! its own header, so the dock skin draws it bare.
//!
//! Hidden (Ctrl B), the Code view keeps a thin strip at its left edge
//! ("Sidebar hidden"): the panel draws that strip while collapsed, one icon
//! per tab; clicking one asks to show the sidebar on that tab
//! ([`SidebarEvent::Expand`]). The Code view owns hiding and showing.

pub mod ai_replace;
pub mod find;
pub mod outline;
pub(crate) mod parts;
pub mod replace;
pub mod search;

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState, panel_handle, register_panel},
    kbd::Kbd,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::{
    kit::Control as _,
    panes::{
        PaneDeps,
        explorer::{self, FileTree, TreeEvent},
        panel_state,
    },
    theme::tokens,
};
use outline::OutlineView;
use search::SearchView;

pub const PANEL_NAME: &str = "dove.sidebar";

/// The sidebar's tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarTab {
    #[default]
    Files,
    Search,
    Outline,
}

impl SidebarTab {
    pub const ALL: [SidebarTab; 3] = [SidebarTab::Files, SidebarTab::Search, SidebarTab::Outline];

    pub fn label(self) -> &'static str {
        match self {
            SidebarTab::Files => "Files",
            SidebarTab::Search => "Search",
            SidebarTab::Outline => "Outline",
        }
    }

    /// The hidden strip's icon for the tab.
    fn icon(self) -> (IconName, f32) {
        match self {
            SidebarTab::Files => (IconName::FolderOpen, 14.),
            SidebarTab::Search => (IconName::Search, 14.),
            SidebarTab::Outline => (IconName::ListChecks, 15.),
        }
    }
}

/// What the sidebar asks of the Code view.
pub enum SidebarEvent {
    /// The hidden strip's icon for this tab was clicked: show the sidebar
    /// on it.
    Expand(SidebarTab),
}

/// The tab shown, kept with the layout.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct SidebarState {
    #[serde(default)]
    tab: SidebarTab,
}

/// The builder for saved layouts, and the tabs' keys.
pub fn register(cx: &mut App) {
    explorer::register(cx);
    search::register(cx);
    outline::register(cx);
    register_panel(cx, PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let state: SidebarState = match context.info() {
            gpui_kit::component::dock::PanelInfo::Panel(value) => serde_json::from_value(value.clone()).unwrap_or_default(),
            _ => SidebarState::default(),
        };
        panel_handle(cx.new(|cx| {
            let mut panel = SidebarPanel::new(deps, window, cx);
            panel.tab = state.tab;
            panel
        }))
    });
}

pub struct SidebarPanel {
    focus_handle: FocusHandle,
    tab: SidebarTab,
    collapsed: bool,
    tree: Entity<FileTree>,
    search: Entity<SearchView>,
    outline: Entity<OutlineView>,
    /// The file in front the tree last revealed.
    followed: Option<std::path::PathBuf>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for SidebarPanel {}
impl EventEmitter<SidebarEvent> for SidebarPanel {}

impl SidebarPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| FileTree::new(deps.clone(), window, cx));
        let search = cx.new(|cx| SearchView::new(deps.clone(), window, cx));
        let workspace = deps.workspace.upgrade();
        let outline = cx.new(|cx| OutlineView::new(deps, window, cx));
        let mut subscriptions = vec![cx.subscribe_in(&tree, window, |this, _, event: &TreeEvent, window, cx| match event {
            TreeEvent::SearchIn(folder) => this.search_in(folder, window, cx),
        })];
        // The tree shows the file in front: on start (once the workspace
        // is done building the layout) and as tabs change.
        if let Some(workspace) = workspace {
            subscriptions.push(cx.observe(&workspace, |this, workspace, cx| this.follow_active(&workspace, cx)));
            cx.defer_in(window, move |this, _, cx| this.follow_active(&workspace, cx));
        }
        Self {
            focus_handle: cx.focus_handle(),
            tab: SidebarTab::Files,
            collapsed: false,
            tree,
            search,
            outline,
            followed: None,
            _subscriptions: subscriptions,
        }
    }

    /// Reveal the file in front when it changed since the last time.
    fn follow_active(&mut self, workspace: &Entity<crate::workspace::Workspace>, cx: &mut Context<Self>) {
        let Some(path) = workspace.read(cx).active_file().map(|file| file.read(cx).path().to_path_buf()) else {
            return;
        };
        if self.followed.as_ref() != Some(&path) {
            self.reveal(&path, cx);
            self.followed = Some(path);
        }
    }

    /// Expand the folders leading to `path` and select it in the tree.
    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.tree.update(cx, |tree, cx| tree.reveal(path, cx));
    }

    /// Expand the folders leading to `path`, expand `path` itself, and select it.
    pub fn reveal_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.tree.update(cx, |tree, cx| tree.reveal_folder(path, cx));
    }

    /// The currently active sidebar tab.
    pub fn tab(&self) -> SidebarTab {
        self.tab
    }

    /// Show `tab` with the keys in it (the query field on Search).
    pub fn show_tab(&mut self, tab: SidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        match tab {
            SidebarTab::Files => self.tree.focus_handle(cx).focus(window, cx),
            SidebarTab::Search => self.search.clone().update(cx, |search, cx| search.focus_query(window, cx)),
            SidebarTab::Outline => self.outline.focus_handle(cx).focus(window, cx),
        }
        cx.notify();
    }

    /// Find in folder: Search with `folder` in Only (the tree's Find in folder).
    pub fn search_in(&mut self, folder: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_folder(folder, window, cx));
        self.show_tab(SidebarTab::Search, window, cx);
    }

    /// Search the project for `text`: the Search tab with it as the query,
    /// searched, its field focused (Ctrl K's "Search inside files for …").
    pub fn search_for(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(SidebarTab::Search, window, cx);
        self.search.update(cx, |search, cx| search.search_for(text, window, cx));
    }

    /// Draw the hidden strip instead of the tabs (the Code view sets it
    /// when it hides the sidebar).
    pub fn set_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.collapsed != collapsed {
            self.collapsed = collapsed;
            cx.notify();
        }
    }

    /// The Search tab's query while the Search tab shows.
    #[cfg(test)]
    pub(crate) fn searching_for(&self, cx: &App) -> Option<String> {
        (self.tab == SidebarTab::Search).then(|| self.search.read(cx).query_text(cx))
    }

    /// The tab, the tree, the search and the outline, for the automation's
    /// `state`.
    #[cfg(automation)]
    pub(crate) fn automation_state(&self, cx: &App) -> serde_json::Value {
        serde_json::json!({
            "tab": self.tab.label(),
            "collapsed": self.collapsed,
            "files": self.tree.read(cx).automation_state(cx),
            "search": self.search.read(cx).automation_state(cx),
            "outline": self.outline.read(cx).automation_state(),
        })
    }

    /// The header: the three tabs, and + on Files.
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        h_flex()
            .flex_none()
            .h(px(40.))
            .px(px(8.))
            .id("sidebar-header")
            .role(accesskit::Role::TabList)
            .aria_label("Sidebar")
            .gap(px(2.))
            .children(SidebarTab::ALL.into_iter().map(|tab| {
                let selected = self.tab == tab;
                div()
                    .id(("sidebar-tab", tab as usize))
                    .flex_none()
                    .py(px(4.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .line_height(px(15.))
                    .when(selected, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                    .when(!selected, |this| this.text_color(t.text_secondary).hover(|this| this.bg(t.surface_hover)))
                    .control(accesskit::Role::Tab, tab.label(), &t)
                    .aria_selected(selected)
                    .child(tab.label())
                    .on_click(cx.listener(move |this, _, window, cx| this.show_tab(tab, window, cx)))
            }))
            .child(div().flex_1())
            .when(self.tab == SidebarTab::Files, |this| {
                this.child(
                    div()
                        .id("sidebar-new-file")
                        .control(accesskit::Role::Button, "New file", &t)
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(26.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text_muted))
                        .managed_tooltip(|window, cx| {
                            Tooltip::new("New file").action(&explorer::NewFile, Some("DoveExplorer")).build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.tree.update(cx, |tree, cx| tree.new_at_selection(false, window, cx));
                        })),
                )
            })
    }

    /// The hidden sidebar's strip: one icon per tab.
    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        v_flex().id("sidebar-rail").size_full().items_center().gap(px(4.)).py(px(8.)).px(px(4.)).bg(t.chrome_bg).children(
            SidebarTab::ALL.into_iter().map(|tab| {
                let current = self.tab == tab;
                let (icon, size) = tab.icon();
                div()
                    .id(("sidebar-rail-tab", tab as usize))
                    .control(accesskit::Role::Button, format!("Show {}", tab.label()), &t)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(current, |this| this.bg(t.surface_active))
                    .when(!current, |this| this.hover(|this| this.bg(t.surface_hover)))
                    .child(Icon::new(icon).size(px(size)).text_color(if current { t.text } else { t.text_muted }))
                    // Beside the strip, as drawn, with Ctrl B: the binding
                    // without a context (a focused editor's keys would hide
                    // it from a lookup in the focus's contexts). Ctrl B is
                    // bound to ToggleExplorer too (the same toggle), and the
                    // later binding wins the lookup.
                    .managed_tooltip_at(gpui_kit::component::Placement::Right, move |window, cx| {
                        let keys = Kbd::global_binding_for_action(&crate::actions::ToggleSidebar, window)
                            .or_else(|| Kbd::global_binding_for_action(&crate::actions::ToggleExplorer, window));
                        Tooltip::new(format!("Show {}", tab.label())).key_binding(keys).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        cx.emit(SidebarEvent::Expand(tab));
                    }))
            }),
        )
    }
}

impl Focusable for SidebarPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.tab {
            SidebarTab::Files => self.tree.focus_handle(cx),
            SidebarTab::Search => self.search.focus_handle(cx),
            SidebarTab::Outline => self.outline.focus_handle(cx),
        }
    }
}

impl BasePanel for SidebarPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        panel_state(PANEL_NAME, &SidebarState { tab: self.tab })
    }
}

impl Panel for SidebarPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.tab.label().into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.tab.label()
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl Render for SidebarPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if self.collapsed {
            return self.render_rail(cx).into_any_element();
        }
        let body: AnyElement = match self.tab {
            SidebarTab::Files => self.tree.clone().into_any_element(),
            SidebarTab::Search => self.search.clone().into_any_element(),
            SidebarTab::Outline => self.outline.clone().into_any_element(),
        };
        v_flex()
            .id("dove-sidebar")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.chrome_bg)
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}
