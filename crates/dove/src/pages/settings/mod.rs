//! The Settings page (frames "Dove IDE · Settings · …" and "Settings page ·
//! interactions"): a page in the window like Agents, Changes and Run. On the
//! left: "‹ Code  Settings  Esc" back to the view it was opened from, the
//! search ("/" focuses it), "Applies to: All projects | <project> only",
//! the eleven pages, and "Edit settings.json" and "Import from VS Code or
//! Cursor". On the right: the page's settings, drawn from the registry
//! (`crate::settings::registry`) with the row kit ([`kit`]); or, while
//! searching, every match grouped by page. Every change saves at once; a
//! change that needs a restart shows the restart banner.

pub mod about;
pub mod agents;
pub mod ai;
pub mod appearance;
pub mod editor;
pub mod general;
pub mod git;
pub mod import;
pub mod json;
pub mod keys;
pub mod notifications;
pub mod permissions;
mod picker;
pub mod projects;
pub mod restart;
pub mod rows;
pub mod rules;
pub mod sessions;
pub mod spending;
pub mod terminal;
pub mod tools;

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{self, Control as _},
    panes::PaneDeps,
    settings::{
        registry::{self, Control, Def, Page, PageDef, Setting},
        store::{self, RowCx, Scope},
    },
    theme::{Tokens, tokens, with_alpha},
    views::ViewKind,
};

pub const PANEL_NAME: &str = "dove.page.settings";

/// Every page, in the navigation's order.
pub const PAGES: &[&PageDef] = &[
    &general::PAGE,
    &notifications::PAGE,
    &permissions::PAGE,
    &appearance::PAGE,
    &editor::PAGE,
    &terminal::PAGE,
    &ai::PAGE,
    &agents::PAGE,
    &spending::PAGE,
    &tools::PAGE,
    &git::PAGE,
    &keys::PAGE,
    &projects::PAGE,
    &about::PAGE,
];

/// The navigation's width.
const NAV_WIDTH: f32 = 260.;
/// The single-column content's inner maximum width (704 px, matching the
/// original 760 px column minus its 56 px left padding).
const SINGLE_COLUMN_MAX: f32 = 704.;
/// The content column's vertical padding (top, bottom) and wide horizontal
/// padding; horizontal padding narrows smoothly on smaller panes.
const CONTENT_PAD: (f32, f32, f32) = (28., 40., 56.);
const MIN_CONTENT_PAD_X: f32 = 20.;
/// The gap between the two columns of Notifications and Spending, and the
/// minimum width the left column needs before the right column stacks below it.
const TWO_COLUMN_GAP: f32 = 28.;
const TWO_COLUMN_MIN_LEFT: f32 = 500.;
/// How long a jump to a setting (Board › Flows, "Raise the budget") keeps
/// its section at the top while the page above it still fills in.
const GOTO_HOLD: Duration = Duration::from_millis(1500);

/// Once at startup: settings.jsonc schemas for the JSON server's hints, the
/// global OS settings watcher, and General › Check for updates.
pub fn init(cx: &mut App) {
    json::provide_schema();
    store::start_watcher(cx);
    if crate::settings::store::get::<bool>(general::CHECK_UPDATES, None) {
        crate::shell::updates::check_now(cx);
    }
}

/// The Settings page.
pub struct SettingsView {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    page: Page,
    search: Entity<InputState>,
    query: String,
    /// "<project> only" is picked in Applies to.
    project_only: bool,
    /// The view "‹" goes back to.
    back: ViewKind,
    scroll: ScrollHandle,
    /// The list of pages, in a window too short for it.
    nav_scroll: ScrollHandle,
    /// The setting whose section the page scrolls to, and until when it
    /// keeps it there (what is above it may still be loading: the guard
    /// packs above Flows), and where the content's top was drawn this frame
    /// (it measures from there).
    goto: Rc<Cell<Option<(&'static str, Instant)>>>,
    content_top: Rc<Cell<Pixels>>,
    /// Settings waiting for a restart whose banner was put off with Later.
    later: Vec<&'static str>,
    import: Option<Entity<import::ImportDialog>>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        let mut subscriptions = vec![
            cx.subscribe_in(&search, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.query = input.read(cx).value().trim().to_string();
                    this.scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
            }),
            cx.observe_global::<store::Changed>(|_, cx| cx.notify()),
            cx.observe_global::<crate::shell::updates::Updates>(|_, cx| cx.notify()),
        ];
        // Settings › Permissions' rows turn on as macOS reports them.
        if let Some(permissions) = crate::system_permissions::Permissions::global(cx) {
            subscriptions.push(cx.observe(&permissions, |_, _, cx| cx.notify()));
        }
        // Settings › Agents › Default team follows flows and default mappings.
        if let Some(library) = crate::flow_triggers::FlowLibrary::global(cx) {
            subscriptions.push(cx.observe(&library, |_, _, cx| cx.notify()));
        }
        Self {
            deps,
            focus_handle: cx.focus_handle(),
            page: Page::General,
            search,
            query: String::new(),
            project_only: false,
            back: ViewKind::Code,
            scroll: ScrollHandle::new(),
            nav_scroll: ScrollHandle::new(),
            goto: Rc::default(),
            content_top: Rc::default(),
            later: Vec::new(),
            import: None,
            _subscriptions: subscriptions,
        }
    }

    /// Show `page`, coming from view `back`; with `at`, scrolled to that
    /// setting's section (the budget banner's "Raise the budget": Spending).
    pub fn show(&mut self, page: Page, at: Option<&'static str>, back: ViewKind, window: &mut Window, cx: &mut Context<Self>) {
        if back != ViewKind::Settings {
            self.back = back;
        }
        self.set_page(page, cx);
        self.clear_search(window, cx);
        self.goto.set(at.map(|at| (at, Instant::now() + GOTO_HOLD)));
        // Files edited elsewhere (a pull, another editor) apply now.
        store::reload(cx);
        crate::flow_triggers::FlowLibrary::refresh_global(cx);
        if at.is_none() {
            self.search.update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    /// Drawn in the section of the setting [`Self::goto`] names: scrolls
    /// so the section starts at the top, and keeps it there for
    /// [`GOTO_HOLD`] or until the page is scrolled.
    fn goto_marker(&self) -> AnyElement {
        let (scroll, goto, content_top) = (self.scroll.clone(), self.goto.clone(), self.content_top.clone());
        canvas(
            move |bounds, window, _| {
                let Some((_, until)) = goto.get() else { return };
                if Instant::now() >= until {
                    goto.set(None);
                    return;
                }
                // Where the section sits in the content (both are drawn
                // scrolled alike), whatever the page is scrolled to.
                let y = bounds.origin.y - content_top.get() - px(CONTENT_PAD.0);
                let target = point(px(0.), -y.max(px(0.)));
                if scroll.offset() != target {
                    scroll.set_offset(target);
                }
                window.refresh();
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_0()
        .into_any_element()
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            self.search.update(cx, |input, cx| input.set_value("", window, cx));
            self.query.clear();
        }
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    fn pick(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.set_page(page, cx);
        rules::close(cx);
        self.clear_search(window, cx);
        kit::Popup::close(cx);
        cx.notify();
    }

    /// Settings › Permissions checks macOS again each time it is opened, and
    /// Settings › Agents refreshes saved flows and default-team mappings.
    fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        if let Some(ix) = PAGES.iter().filter(|page| page.id.shown()).position(|shown| shown.id == page) {
            self.nav_scroll.scroll_to_item(ix);
        }
        if page == Page::Permissions {
            crate::system_permissions::Permissions::refresh_global(cx);
        } else if page == Page::Agents {
            crate::flow_triggers::FlowLibrary::refresh_global(cx);
        }
    }

    /// The project whose own settings the page shows, if any: the one the
    /// window shows, unless it is on an SSH host
    /// ([`store::has_project_settings`]).
    fn root(&self, cx: &App) -> Option<PathBuf> {
        self.shown(cx).filter(|root| store::has_project_settings(root))
    }

    /// The project the window shows, if any.
    fn shown(&self, cx: &App) -> Option<PathBuf> {
        let project = self.deps.project.read(cx);
        (!project.is_none()).then(|| project.root().to_path_buf())
    }

    fn scope(&self, cx: &App) -> Scope {
        match self.root(cx) {
            Some(root) if self.project_only => Scope::Project(root),
            _ => Scope::User,
        }
    }

    /// Back to the view Settings was opened from.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        kit::Popup::close(cx);
        let back = self.back;
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.leave_settings(back, window, cx));
        });
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified() {
            return;
        }
        let in_search = self.search.read(cx).focus_handle(cx).is_focused(window);
        match key {
            "escape" => {
                cx.stop_propagation();
                if kit::Popup::is_open(cx) {
                    kit::Popup::close(cx);
                } else if crate::shell::updates::dialog_open(window, cx) {
                    crate::shell::updates::close_dialog(cx);
                } else if crate::ai::dismiss(cx) {
                } else if self.import.is_some() {
                    self.import = None;
                    cx.notify();
                } else if in_search && !self.query.is_empty() {
                    self.clear_search(window, cx);
                    cx.notify();
                } else {
                    self.leave(window, cx);
                }
            }
            "/" if self.focus_handle.is_focused(window) => {
                cx.stop_propagation();
                self.search.update(cx, |input, cx| input.focus(window, cx));
            }
            _ => {}
        }
    }

    /// The settings of `page` that show here, in order.
    fn shown_settings(page: &'static PageDef, cx: &App) -> impl Iterator<Item = &'static Setting> {
        page.settings.iter().filter(move |setting| setting.shown(cx))
    }

    /// The search's matches by page: every page, with its matching settings
    /// (rows; of section notes and headers only those that are settings or
    /// controls of their own: Keyboard shortcuts' "Start from", Agents' "New
    /// tasks start in", the Add of providers and tool servers).
    fn matches(&self, cx: &App) -> Vec<(&'static PageDef, Vec<&'static Setting>)> {
        PAGES
            .iter()
            .filter(|page| page.id.shown())
            .map(|page| {
                let found = Self::shown_settings(page, cx)
                    .filter(|setting| match setting.control {
                        Control::Note(_) | Control::NoteWith(_) => false,
                        Control::Header(_) => setting.default != Def::Null || !setting.words.is_empty(),
                        _ => true,
                    })
                    .filter(|setting| registry::matches(setting, page.title, &self.query))
                    .collect();
                (*page, found)
            })
            .collect()
    }

    fn render_nav(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let counts =
            (!self.query.is_empty()).then(|| self.matches(cx).into_iter().map(|(page, found)| (page.id, found.len())).collect::<Vec<_>>());
        let project = self.shown(cx).map(|root| rows::project_name(&root));
        // With no project open, Settings was opened over the start screen.
        let back_label = match self.back {
            _ if project.is_none() => "Start",
            ViewKind::Agents => "Agents",
            ViewKind::Changes => "Changes",
            ViewKind::Run => "Run",
            _ => "Code",
        };
        let searching = self.search.read(cx).focus_handle(cx).is_focused(window);
        let back = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .pl(px(10.))
            .pr(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .id("settings-back")
                    .control(gpui_kit::accesskit::Role::Button, format!("Back to {back_label}"), &t)
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .pl(px(6.))
                    .pr(px(8.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .on_click(cx.listener(|this, _, window, cx| this.leave(window, cx)))
                    .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(t.text))
                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child(back_label)),
            )
            .child(div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Settings"))
            .child(div().flex_1())
            .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).line_height(px(15.)).text_color(t.text_faint).child("Esc"));
        let search = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .h(px(30.))
            .px(px(10.))
            .rounded(px(7.))
            .bg(t.surface_subtle)
            .when(searching, |this| this.border(px(1.5)).border_color(t.blue))
            .when(!searching, |this| this.border_1().border_color(t.border_subtle))
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(if searching { t.text_secondary } else { t.text_faint }))
            .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5))))
            .when(self.query.is_empty(), |this| {
                this.child(
                    div().font_family(t.mono_font.clone()).text_size(px(11.)).line_height(px(15.)).text_color(t.text_faint).child("/"),
                )
            })
            .when(!self.query.is_empty(), |this| {
                this.child(
                    div()
                        .id("settings-search-clear")
                        .control(gpui_kit::accesskit::Role::Button, "Clear the search", &t)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_search(window, cx);
                            cx.notify();
                        }))
                        .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted)),
                )
            });
        let profile_badge = dove_home::active_profile().map(|name| {
            let scope = dove_config::user_layer_scope();
            rows::provenance_tag(ElementId::Name(format!("settings-profile-{name}").into()), &scope, &t)
        });
        let cli_overlay_badge = dove_config::has_cli_overlays().then(|| {
            let first = dove_config::cli_overlays().into_iter().next().map(|(p, _)| p).unwrap_or_default();
            rows::provenance_tag(ElementId::Name("settings-cli-overlays".into()), &dove_config::LayerScope::CliOverlay(first), &t)
        });
        let scope = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .when(profile_badge.is_some() || cli_overlay_badge.is_some(), |this| {
                this.child(
                    div().flex().flex_wrap().items_center().gap(px(4.)).pb(px(4.)).children(profile_badge).children(cli_overlay_badge),
                )
            })
            .child(
                div()
                    .text_size(px(10.5))
                    .line_height(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_muted)
                    .child("APPLIES TO"),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(7.))
                    .bg(t.surface_subtle)
                    .child(self.scope_option("scope-all", "All projects".into(), !self.project_only, false, &t, cx))
                    .child(self.scope_option(
                        "scope-project",
                        format!("{} only", project.clone().unwrap_or_else(|| "Project".into())).into(),
                        self.project_only,
                        true,
                        &t,
                        cx,
                    )),
            );
        let pages =
            div().flex().flex_col().gap(px(1.)).px(px(8.)).py(px(4.)).children(PAGES.iter().filter(|page| page.id.shown()).map(|page| {
                let id = page.id;
                let count = counts.as_ref().and_then(|counts| counts.iter().find(|(page, _)| *page == id)).map(|(_, n)| *n);
                let selected = counts.is_none() && self.page == id;
                let dim = count == Some(0);
                div()
                    .id(ElementId::Name(format!("settings-nav-{}", page.title).into()))
                    .control(
                        gpui_kit::accesskit::Role::Tab,
                        match count {
                            Some(n) => format!("{}, {n} found", page.title),
                            None => page.title.to_string(),
                        },
                        &t,
                    )
                    .aria_selected(selected)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(9.))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(with_alpha(t.blue, 0x2e)))
                    .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(id, window, cx)))
                    .child(nav_icon(id, page.icon, if dim { t.text_faint } else { t.text_secondary }))
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(16.))
                            .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                            .text_color(if dim { t.text_faint } else { t.text })
                            .child(page.title),
                    )
                    .child(div().flex_1())
                    .when_some(count, |this, n| {
                        this.child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(14.))
                                .text_color(if dim { t.text_faint } else { t.text_secondary })
                                .child(n.to_string()),
                        )
                    })
            }));
        let foot_link = |id: &'static str, icon: IconName, text: &'static str| {
            div()
                .id(id)
                .control(gpui_kit::accesskit::Role::Link, text, &t)
                .flex()
                .items_center()
                .gap(px(7.))
                .cursor_pointer()
                .text_color(t.text_secondary)
                .hover(|this| this.text_color(t.text))
                .child(Icon::new(icon).size(px(12.)))
                .child(div().text_size(px(12.5)).line_height(px(15.)).child(text))
        };
        let edit_label =
            if store::user_file().extension().is_some_and(|ext| ext == "jsonc") { "Edit settings.jsonc" } else { "Edit settings.json" };
        let foot = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(12.))
            .pb(px(14.))
            .px(px(16.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(foot_link("settings-edit-json", IconName::Braces, edit_label).on_click(cx.listener(|this, _, window, cx| {
                let workspace = this.deps.workspace.clone();
                window.defer(cx, move |window, cx| json::open(&workspace, window, cx));
            })))
            .child(foot_link("settings-import", IconName::ArrowDown, "Import from VS Code or Cursor").on_click(cx.listener(
                |this, _, window, cx| {
                    let dialog = cx.new(|cx| import::ImportDialog::new(window, cx));
                    this._subscriptions.push(cx.subscribe(&dialog, |this, _, _: &import::ImportDone, cx| {
                        this.import = None;
                        cx.notify();
                    }));
                    this.import = Some(dialog);
                    cx.notify();
                },
            )))
            .child(foot_link("settings-import-sessions", IconName::MessagesSquare, "Import or back up sessions").on_click(
                |_, window, cx| {
                    window.dispatch_action(Box::new(crate::actions::ImportSessions), cx);
                },
            ));
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.chrome_bg)
            .child(back)
            .child(div().flex().flex_col().gap(px(10.)).pt(px(12.)).px(px(12.)).pb(px(8.)).child(search).child(scope))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(pages.id("settings-nav").size_full().overflow_y_scroll().track_scroll(&self.nav_scroll))
                    .child(kit::scrollbar("settings-nav-scrollbar", &self.nav_scroll, &t)),
            )
            .child(foot)
            .into_any_element()
    }

    fn scope_option(
        &self,
        id: &'static str,
        label: SharedString,
        on: bool,
        project: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let has_project = self.root(cx).is_some();
        let on_host = project && !has_project && self.shown(cx).is_some();
        div()
            .id(id)
            .control(gpui_kit::accesskit::Role::RadioButton, label.clone(), t)
            .aria_toggled(gpui_kit::accesskit::Toggled::from(on))
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .justify_center()
            .items_center()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(5.))
            .when(on, |this| this.bg(t.surface_active))
            .when(!on && (has_project || !project), |this| this.cursor_pointer().hover(|this| this.bg(t.surface_hover)))
            .when(project && !has_project, |this| this.opacity(0.5))
            .when(on_host, |this| {
                this.tooltip(|window, cx| {
                    Tooltip::new("This project is on an SSH host: dove can't keep its own settings there yet.").build(window, cx)
                })
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if !project || this.root(cx).is_some() {
                    this.project_only = project;
                    kit::Popup::close(cx);
                    cx.notify();
                }
            }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                    .when(!on, |this| this.text_color(t.text_secondary))
                    .child(label),
            )
    }

    /// `settings` (one page's, or one section's) as cards under their
    /// sections, with section headers and notes as declared.
    fn render_sections(&self, settings: Vec<&'static Setting>, window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
        let t = tokens(cx);
        let scope = self.scope(cx);
        let root = self.root(cx);
        registry::sections(settings)
            .into_iter()
            .filter_map(|(title, entries)| {
                let goto_id = self.goto.get().map(|(id, _)| id);
                let goto = goto_id.is_some_and(|id| entries.iter().any(|setting| setting.id == id));
                let mut goto_row = None;
                let mut header: Option<AnyElement> = None;
                let mut notes = Vec::new();
                let mut rows = Vec::new();
                let mut all_blocks = true;
                // "<project> only" lists only what a project can change.
                let project_only = matches!(scope, Scope::Project(_));
                let mut left_out = false;
                for setting in entries {
                    let row = RowCx::new(setting, scope.clone(), root.clone());
                    match setting.control {
                        Control::Header(render) => header = Some(render(&row, window, cx)),
                        Control::Note(text) => notes.push(kit::note(text, &t).into_any_element()),
                        Control::NoteWith(text) => notes.extend(text(cx).map(|text| kit::note(text, &t).into_any_element())),
                        _ if project_only && !setting.project && !matches!(setting.control, Control::Block(_)) => left_out = true,
                        _ => {
                            all_blocks &= matches!(setting.control, Control::Block(_));
                            if goto_id == Some(setting.id) {
                                goto_row = Some(rows.len());
                            }
                            rows.push(rows::setting_row(&row, window, cx));
                        }
                    }
                }
                // Blocks of a section with no title stand on the page by
                // themselves (About's version and community cards); every
                // other section is a card.
                if left_out && rows.is_empty() {
                    return None;
                }
                let bare = title.is_empty() && all_blocks;
                // A bare section's blocks stand apart (Guards, Flows, the
                // dock): go to the block itself, not the first of them.
                let row_goto = goto_row.filter(|_| bare);
                if let Some(ix) = row_goto {
                    let row = std::mem::replace(&mut rows[ix], div().into_any_element());
                    rows[ix] = div().relative().w_full().child(row).child(self.goto_marker()).into_any_element();
                }
                let body: Option<AnyElement> = if rows.is_empty() {
                    None
                } else if bare {
                    Some(div().flex().flex_col().gap(px(22.)).w_full().children(rows).into_any_element())
                } else {
                    Some(kit::card(rows, &t).into_any_element())
                };
                let header_given = header.is_some();
                let title_row = header.unwrap_or_else(|| {
                    div()
                        .px(px(4.))
                        .text_size(px(12.5))
                        .line_height(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_secondary)
                        .child(title)
                        .into_any_element()
                });
                Some(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .w_full()
                        .when(!title.trim().is_empty() || header_given, |this| this.child(title_row))
                        .children(body)
                        .children(notes)
                        .when(goto && row_goto.is_none(), |this| this.child(self.goto_marker()))
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn render_page(&mut self, layout: ContentLayout, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let page = self.page.def();
        let mut out = Vec::new();
        let header = match (self.scope(cx), self.root(cx)) {
            (Scope::Project(_), Some(root)) => {
                let name = rows::project_name(&root);
                rows::page_header(
                    page.title,
                    Some(rows::project_tag(format!("{name} only"), &t).into_any_element()),
                    format!("Only for {name}. Saved in .dove/settings.json, so everyone on this project gets them."),
                    &t,
                )
            }
            _ => rows::page_header(page.title, None, page.subtitle, &t),
        };
        let settings: Vec<&'static Setting> = Self::shown_settings(page, cx).collect();
        // Notifications and Spending: what the page is about on the left
        // (its blocks with no section), its settings in a column on the
        // right (with the right column's own blocks, ids ending ".side").
        // When the viewport is too narrow for both columns, stack the right
        // column below the left one so nothing clips off the right edge.
        if two_columns(page.id).is_some() {
            let (left, right): (Vec<&'static Setting>, Vec<&'static Setting>) =
                settings.into_iter().partition(|setting| setting.section.is_empty() && !setting.id.ends_with(".side"));
            let left = self.render_sections(left, window, cx);
            let right = self.render_sections(right, window, cx);
            if let Some((left_max, right_top)) = layout.side_by_side {
                out.push(
                    div()
                        .flex()
                        .w_full()
                        .gap(px(TWO_COLUMN_GAP))
                        .child(div().flex().flex_1().min_w_0().max_w(px(left_max)).flex_col().gap(px(18.)).child(header).children(left))
                        .child(div().flex().flex_none().flex_col().gap(px(18.)).w(px(TWO_COLUMN_RIGHT)).pt(px(right_top)).children(right))
                        .into_any_element(),
                );
                return out;
            }
            out.push(div().flex().flex_col().w_full().gap(px(18.)).child(header).children(left).children(right).into_any_element());
            return out;
        }
        out.push(header.into_any_element());
        out.extend(self.render_sections(settings, window, cx));
        out
    }

    fn render_results(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let mut found: Vec<_> = self.matches(cx).into_iter().filter(|(_, found)| !found.is_empty()).collect();
        // Pages with a setting named by the query first ("delay": Editor's
        // Refresh delay before General's Save automatically).
        let query = self.query.to_lowercase();
        found.sort_by_key(|(_, settings)| {
            !settings.iter().any(|setting| {
                let label = setting.label.to_lowercase();
                query.split_whitespace().all(|word| label.contains(word))
            })
        });
        let total: usize = found.iter().map(|(_, found)| found.len()).sum();
        let mut out = Vec::new();
        let subtitle = match (total, found.len()) {
            (0, _) => "No setting matches. Try fewer or other words.".to_string(),
            (1, _) => "1 setting.".to_string(),
            (n, 1) => format!("{n} settings in 1 section."),
            (n, sections) => format!("{n} settings in {sections} sections."),
        };
        out.push(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(20.))
                        .line_height(px(24.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(format!("Results for \u{201c}{}\u{201d}", self.query)),
                )
                .child(div().text_size(px(13.)).line_height(px(19.)).text_color(t.text_muted).child(subtitle))
                .into_any_element(),
        );
        let scope = self.scope(cx);
        let root = self.root(cx);
        for (page, settings) in found {
            let rows = settings
                .into_iter()
                .map(|setting| {
                    let mut row = RowCx::new(setting, scope.clone(), root.clone());
                    row.in_search = true;
                    rows::setting_row(&row, window, cx)
                })
                .collect();
            let card = kit::card(rows, &t).bg(with_alpha(t.blue, 0x14)).border_color(with_alpha(t.blue, 0x1f));
            out.push(kit::section(page.title, card, &t).into_any_element());
        }
        out
    }

    fn render_banner(&self, pad_x: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let waiting: Vec<&'static Setting> =
            store::awaiting_restart(self.root(cx).as_deref()).into_iter().filter(|setting| !self.later.contains(&setting.id)).collect();
        let first = waiting.first()?;
        let what = match (waiting.len(), first.restart) {
            (1, Some(what)) if !what.is_empty() => what.to_string(),
            (1, _) => "apply the change".to_string(),
            (n, _) => format!("apply {n} changes"),
        };
        let ids: Vec<&'static str> = waiting.iter().map(|setting| setting.id).collect();
        let view = cx.entity().downgrade();
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bg(t.panel_bg)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.))
                        .min_h(px(44.))
                        .py(px(8.))
                        .pl(px(pad_x))
                        .pr(px(pad_x.min(20.)))
                        .bg(with_alpha(t.blue, 0x1a))
                        .border_b_1()
                        .border_color(with_alpha(t.blue, 0x59))
                        .child(Icon::new(IconName::RefreshCw).size(px(15.)).text_color(t.blue))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.))
                                .text_size(px(12.5))
                                .line_height(px(15.))
                                .text_color(t.text)
                                .child(format!("Restart Dove to {what}. Your tasks and open files come back.")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    kit::outline_button("restart-later", "Later", &t, move |_, cx| {
                                        let _ = view.update(cx, |view, cx| {
                                            view.later.extend(ids.iter().copied());
                                            cx.notify();
                                        });
                                    })
                                    .px(px(10.)),
                                )
                                .child(kit::primary_button("restart-now", "Restart now", &t, |_, cx| restart::restart(cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    /// A settings file dove can't read (syntax error), per-field validation
    /// diagnostics, or an optional legacy-key migration banner.
    fn render_unreadable(&self, pad_x: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let user_path = store::user_file();
        let user_name = user_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "settings.jsonc".to_owned());

        let (file, name, headline, detail, show_migrate) = if let Some(why) = crate::settings::user_file_error() {
            (
                user_path,
                user_name.clone(),
                format!("dove can't read {user_name}, so it keeps the settings it had and saves no change there until it's fixed."),
                why,
                false,
            )
        } else if let Some((proj_file, proj_name, why)) = self.root(cx).and_then(|root| {
            let why = store::project_error(&root)?;
            let pf = store::project_file(&root);
            let pname =
                pf.file_name().map(|n| format!(".dove/{}", n.to_string_lossy())).unwrap_or_else(|| ".dove/settings.jsonc".to_owned());
            Some((pf, pname, why))
        }) {
            (
                proj_file,
                proj_name.clone(),
                format!("dove can't read {proj_name}, so it keeps the settings it had and saves no change there until it's fixed."),
                why,
                false,
            )
        } else {
            let user_diags = store::user_diagnostics();
            if !user_diags.is_empty() {
                let detail = user_diags.iter().take(3).map(dove_config::ConfigDiagnostic::summary).collect::<Vec<_>>().join(" \u{b7} ");
                (
                    user_path,
                    user_name.clone(),
                    format!("Some settings in {user_name} are invalid and fell back to their defaults; all other settings still apply."),
                    detail,
                    false,
                )
            } else if let Some((proj_file, proj_name, proj_diags)) = self.root(cx).and_then(|root| {
                let diags = store::project_diagnostics(&root);
                if diags.is_empty() {
                    return None;
                }
                let pf = store::project_file(&root);
                let pname =
                    pf.file_name().map(|n| format!(".dove/{}", n.to_string_lossy())).unwrap_or_else(|| ".dove/settings.jsonc".to_owned());
                Some((pf, pname, diags))
            }) {
                let detail = proj_diags.iter().take(3).map(dove_config::ConfigDiagnostic::summary).collect::<Vec<_>>().join(" \u{b7} ");
                (
                    proj_file,
                    proj_name.clone(),
                    format!("Some settings in {proj_name} are invalid and fell back to their defaults; all other settings still apply."),
                    detail,
                    false,
                )
            } else if store::needs_migration() {
                (
                    user_path,
                    user_name.clone(),
                    format!("{user_name} uses legacy setting keys (loaded in memory without modifying your file)."),
                    "Migrate to canonical dotted keys when ready (a .bak backup is saved first).".to_owned(),
                    true,
                )
            } else {
                return None;
            }
        };

        let t = tokens(cx);
        let workspace = self.deps.workspace.clone();
        let accent = if show_migrate { t.blue } else { t.warning };
        Some(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(px(10.))
                .py(px(9.))
                .pl(px(pad_x))
                .pr(px(pad_x.min(20.)))
                .bg(with_alpha(accent, 0x1a))
                .border_b_1()
                .border_color(with_alpha(accent, 0x59))
                .child(Icon::new(if show_migrate { IconName::Settings } else { IconName::TriangleAlert }).size(px(15.)).text_color(accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(headline))
                        .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_secondary).child(detail)),
                )
                .when(show_migrate, |this| {
                    this.child(kit::primary_button("settings-migrate-now", "Migrate keys", &t, |_, cx| {
                        if let Err(err) = store::migrate_user_file(cx) {
                            log::warn!("could not migrate settings file: {err:#}");
                        }
                    }))
                })
                .child(kit::outline_button("settings-open-unreadable", format!("Open {name}"), &t, move |window, cx| {
                    let file = file.clone();
                    let workspace = workspace.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| workspace.open_file(file, window, cx));
                    });
                }))
                .into_any_element(),
        )
    }
}

/// The design's size for each page's icon in the navigation.
fn nav_icon_size(page: Page) -> f32 {
    match page {
        Page::General | Page::Agents | Page::Tools => 19.,
        Page::Notifications | Page::Permissions => 16.,
        Page::Appearance | Page::Keys | Page::Spending => 15.,
        Page::Git | Page::Projects | Page::About => 14.,
        Page::Terminal | Page::Ai => 13.,
        Page::Editor => 12.,
    }
}

/// A page's icon in the navigation, centred in a slot as wide as the
/// largest, so every page's name starts at the same place.
fn nav_icon(page: Page, icon: IconName, color: Hsla) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(19.))
        .child(Icon::new(icon).size(px(nav_icon_size(page))).text_color(color))
}

/// The right column of a two-column page (Notifications, Spending).
const TWO_COLUMN_RIGHT: f32 = 380.;

/// A two-column page's left column width and how far down its right
/// column starts (level with the left one's first card).
fn two_columns(page: Page) -> Option<(f32, f32)> {
    match page {
        Page::Notifications => Some((640., 78.)),
        Page::Spending => Some((660., 64.)),
        _ => None,
    }
}

impl EventEmitter<PanelEvent> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SettingsView {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for SettingsView {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Settings".into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Settings"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

/// Responsive geometry for the Settings content area at the current window width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ContentLayout {
    /// Symmetric horizontal padding on both sides of the content column.
    pub pad_x: f32,
    /// Maximum outer width of the content container (including `pad_x` on both sides).
    pub max_width: f32,
    /// `Some((left_max, right_top))` when a two-column page fits side-by-side;
    /// `None` when it should stack into a single fluid column.
    pub side_by_side: Option<(f32, f32)>,
}

/// Available width for the Settings content pane (after the left nav, if shown).
fn content_pane_width(viewport_width: f32) -> f32 {
    let narrow = crate::narrow::Fit::for_width(px(viewport_width)).compact_bar;
    if narrow { viewport_width.max(0.) } else { (viewport_width - NAV_WIDTH - 1.).max(0.) }
}

/// Responsive horizontal padding shared by Settings pages and Permission rules.
pub(crate) fn content_pad_x(viewport_width: f32) -> f32 {
    let pane = content_pane_width(viewport_width);
    let t = (pane - 640.) / (1180. - 640.);
    (MIN_CONTENT_PAD_X + t * (CONTENT_PAD.2 - MIN_CONTENT_PAD_X)).clamp(MIN_CONTENT_PAD_X, CONTENT_PAD.2).round()
}

/// Compute padding, max width, and whether a two-column page fits side-by-side.
pub(crate) fn content_layout(viewport_width: f32, page: Page, searching: bool) -> ContentLayout {
    let pane = content_pane_width(viewport_width);
    let pad_x = content_pad_x(viewport_width);
    let inner = (pane - pad_x * 2.).max(0.);
    let min_two_col = TWO_COLUMN_MIN_LEFT + TWO_COLUMN_GAP + TWO_COLUMN_RIGHT;
    let side_by_side = (!searching).then(|| two_columns(page)).flatten().filter(|_| inner >= min_two_col);
    let max_inner = match side_by_side {
        Some((left_max, _)) => left_max + TWO_COLUMN_GAP + TWO_COLUMN_RIGHT,
        None => SINGLE_COLUMN_MAX,
    };
    ContentLayout { pad_x, max_width: max_inner + pad_x * 2., side_by_side }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // A narrow window: the list of pages becomes a picker at the top.
        let narrow = crate::narrow::Fit::of(window).compact_bar;
        let viewport_width = f32::from(window.viewport_size().width);
        let layout = content_layout(viewport_width, self.page, !self.query.is_empty());
        let nav = (!narrow).then(|| self.render_nav(window, cx));
        let picker = narrow.then(|| self.render_picker_bar(window, cx));
        let body = if self.query.is_empty() { self.render_page(layout, window, cx) } else { self.render_results(window, cx) };
        // Agents › Permission rules, in place of the Agents page.
        let rules_page =
            (self.query.is_empty() && self.page == Page::Agents && rules::is_open(cx)).then(|| rules::render(self.root(cx), window, cx));
        let showing_rules = rules_page.is_some();
        let banner = self.render_banner(layout.pad_x, cx);
        let import = self.import.clone();
        let unreadable = self.render_unreadable(layout.pad_x, cx);
        div()
            .id("settings-page")
            .track_focus(&self.focus_handle)
            .key_context("SettingsPage")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.key_down(event, window, cx)))
            .relative()
            .size_full()
            .flex()
            .gap(px(1.))
            .bg(t.hairline)
            .when_some(nav, |this, nav| this.child(div().flex_none().w(px(NAV_WIDTH)).h_full().child(nav)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(t.panel_bg)
                    .children(picker)
                    .children(unreadable)
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("settings-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .on_scroll({
                                        let goto = self.goto.clone();
                                        move |_, _, _| goto.set(None)
                                    })
                                    .when_some(rules_page, |this, page| {
                                        this.child(crate::motion::enter_fade("settings-rules-in", page, cx))
                                    })
                                    .when(!showing_rules, |this| {
                                        this.child({
                                            let content_top = self.content_top.clone();
                                            let page_key = if self.query.is_empty() { self.page as u64 + 1 } else { 0 };
                                            let content = div()
                                                .relative()
                                                .flex()
                                                .flex_col()
                                                .gap(px(22.))
                                                .w_full()
                                                .max_w(px(layout.max_width))
                                                .pt(px(CONTENT_PAD.0))
                                                .pb(px(CONTENT_PAD.1))
                                                .px(px(layout.pad_x))
                                                .child(
                                                    canvas(move |bounds, _, _| content_top.set(bounds.origin.y), |_, _, _, _| {})
                                                        .absolute()
                                                        .top_0()
                                                        .left_0()
                                                        .size_0(),
                                                )
                                                .children(body);
                                            crate::motion::pop_in(
                                                ElementId::NamedInteger("settings-page-in".into(), page_key),
                                                content,
                                                4.,
                                                cx,
                                            )
                                        })
                                    }),
                            )
                            .child(kit::scrollbar("settings-scrollbar", &self.scroll, &t)),
                    )
                    .children(banner),
            )
            .when_some(import, |this, import| this.child(import))
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn spending_and_notifications_fit_side_by_side_on_wide_and_laptop_windows() {
        for page in [Page::Spending, Page::Notifications] {
            let wide = content_layout(1512., page, false);
            assert!(wide.side_by_side.is_some(), "1512px should fit two columns");
            assert_eq!(wide.pad_x, 56.);

            let laptop = content_layout(1280., page, false);
            assert!(laptop.side_by_side.is_some(), "1280px laptop should fit two columns without clipping");
            let pane = content_pane_width(1280.);
            let inner = pane - laptop.pad_x * 2.;
            assert!(inner >= TWO_COLUMN_MIN_LEFT + TWO_COLUMN_GAP + TWO_COLUMN_RIGHT);
        }
    }

    #[test]
    fn two_column_pages_stack_before_right_column_can_clip() {
        for page in [Page::Spending, Page::Notifications] {
            // Just above the narrow-bar breakpoint: sidebar is still shown, so
            // the content pane is ~900px — too tight for two columns side-by-side.
            let tight = content_layout(1160., page, false);
            assert!(tight.side_by_side.is_none(), "1160px with sidebar should stack into one column");
            assert_eq!(tight.max_width, SINGLE_COLUMN_MAX + tight.pad_x * 2.);

            // Narrow window with top picker bar and 800px width: also stacks cleanly.
            let narrow = content_layout(800., page, false);
            assert!(narrow.side_by_side.is_none(), "800px narrow window should stack");
            assert!(narrow.pad_x >= MIN_CONTENT_PAD_X && narrow.pad_x < CONTENT_PAD.2);
        }
    }

    #[test]
    fn search_and_single_column_pages_stay_single_column_with_symmetric_padding() {
        let general = content_layout(1440., Page::General, false);
        assert!(general.side_by_side.is_none());
        assert_eq!(general.pad_x, 56.);
        assert_eq!(general.max_width, SINGLE_COLUMN_MAX + 112.);

        let searching = content_layout(1512., Page::Spending, true);
        assert!(searching.side_by_side.is_none(), "search results always render in one column");

        let tiny = content_layout(420., Page::General, false);
        assert_eq!(tiny.pad_x, MIN_CONTENT_PAD_X);
    }

    /// Renders the Settings page's scroll shell + responsive two-column /
    /// stacked layout inside a real GPUI window and records each column's
    /// laid-out bounds after `window.draw`.
    #[test]
    fn rendered_settings_layout_fits_within_viewport_across_widths() {
        struct Probe {
            page: Page,
            content: Rc<Cell<Bounds<Pixels>>>,
            left: Rc<Cell<Bounds<Pixels>>>,
            right: Rc<Cell<Bounds<Pixels>>>,
        }

        impl Render for Probe {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let narrow = crate::narrow::Fit::of(window).compact_bar;
                let viewport_width = f32::from(window.viewport_size().width);
                let layout = content_layout(viewport_width, self.page, false);
                let content_cell = self.content.clone();
                let left_cell = self.left.clone();
                let right_cell = self.right.clone();
                let record =
                    |cell: Rc<Cell<Bounds<Pixels>>>| canvas(move |bounds, _, _| cell.set(bounds), |_, _, _, _| {}).absolute().inset_0();
                let left_box = div().relative().h(px(120.)).w_full().child(record(left_cell));
                let right_box = div().relative().h(px(120.)).w_full().child(record(right_cell));
                let body = if let Some((left_max, right_top)) = layout.side_by_side {
                    div()
                        .flex()
                        .w_full()
                        .gap(px(TWO_COLUMN_GAP))
                        .child(div().flex().flex_1().min_w_0().max_w(px(left_max)).flex_col().child(left_box))
                        .child(div().flex().flex_none().flex_col().w(px(TWO_COLUMN_RIGHT)).pt(px(right_top)).child(right_box))
                } else {
                    div().flex().flex_col().w_full().gap(px(18.)).child(left_box).child(right_box)
                };
                let content = div()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(layout.max_width))
                    .pt(px(CONTENT_PAD.0))
                    .pb(px(CONTENT_PAD.1))
                    .px(px(layout.pad_x))
                    .child(record(content_cell))
                    .child(body);
                div().size_full().flex().gap(px(1.)).when(!narrow, |this| this.child(div().flex_none().w(px(NAV_WIDTH)).h_full())).child(
                    div().flex_1().min_w_0().h_full().flex().flex_col().child(
                        div().id("probe-scroll").w_full().flex_1().min_h_0().overflow_y_scroll().child(crate::motion::pop_in(
                            "probe-pop",
                            content,
                            4.,
                            cx,
                        )),
                    ),
                )
            }
        }

        for (width, expect_side_by_side) in [(1512., true), (1280., true), (1160., false), (820., false), (520., false)] {
            let cx = gpui_test::TestAppContext::single();
            let content = Rc::new(Cell::new(Bounds::default()));
            let left = Rc::new(Cell::new(Bounds::default()));
            let right = Rc::new(Cell::new(Bounds::default()));
            let (c, l, r) = (content.clone(), left.clone(), right.clone());
            let window = cx.update(|cx| {
                gpui_kit::init(cx);
                cx.set_reduce_motion(false);
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(width), px(800.))))),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| Probe { page: Page::Spending, content: c, left: l, right: r }),
                )
                .expect("test window opens")
            });
            cx.update(|cx| {
                AnyWindowHandle::from(window)
                    .update(cx, |_, window, cx| {
                        window.draw(cx).clear(cx);
                    })
                    .expect("window draws");
            });

            let layout = content_layout(width, Page::Spending, false);
            let cb = content.get();
            let lb = left.get();
            let rb = right.get();
            let content_right = f32::from(cb.origin.x + cb.size.width);
            let right_edge = f32::from(rb.origin.x + rb.size.width);
            assert!(content_right <= width + 0.5, "width={width}: content container overflows viewport ({content_right} > {width})");
            assert!(
                right_edge <= width - layout.pad_x + 0.5,
                "width={width}: right column overflows padded viewport ({right_edge} > {})",
                width - layout.pad_x
            );
            if expect_side_by_side {
                assert!(
                    f32::from(rb.origin.x) >= f32::from(lb.origin.x + lb.size.width) + TWO_COLUMN_GAP - 0.5,
                    "width={width}: expected side-by-side columns, got left={lb:?} right={rb:?}"
                );
            } else {
                assert!(
                    f32::from(rb.origin.y) >= f32::from(lb.origin.y + lb.size.height) - 0.5,
                    "width={width}: expected stacked columns, got left={lb:?} right={rb:?}"
                );
            }
        }
    }
}
