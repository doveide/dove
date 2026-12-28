//! The window with no project open (frame 146425, and 147295's "Right-click
//! a recent project", "Finding a project" and "No recent projects yet"):
//! Dove's ways in on the left (Open a folder, Clone from GitHub, New
//! project; bringing VS Code's settings, Settings, AI and models), the
//! recent projects on the right, pinned first, each with its branch and
//! when it was last opened, Open and New window on hover, everything it
//! can do on right-click, and a folder that moved offering Locate… or
//! Remove. "Find a project" (Ctrl F) filters by name and folder.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState, MoveDown, MoveUp},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{model, ui};
use crate::{
    display_fmt::{ago, seconds_since},
    kit::{self, Menu, MenuEvent, MenuItem},
    settings::registry::Page,
    theme::{Tokens, tokens, with_alpha},
};

/// What the start screen asks of the window's projects.
pub enum StartEvent {
    Open(PathBuf),
    NewWindow(PathBuf),
    /// The folder moved: pick where it is now.
    Locate(PathBuf),
    Remove(PathBuf),
    TogglePin(PathBuf),
    PickFolder,
    Clone,
    NewProject,
    Bring,
    /// Settings, at this page (Settings, AI and models).
    Settings(Page),
    /// Esc: back to the project All projects shows over.
    Back,
}

/// What the screen knows of a recent project's folder.
#[derive(Clone, Debug, PartialEq)]
struct Folder {
    exists: bool,
    git: bool,
    branch: Option<String>,
}

/// The branch checked out in `root`, from `.git/HEAD` (a short hash when
/// detached).
pub fn branch_of(root: &Path) -> Option<String> {
    let head = std::fs::read_to_string(super::git_dir(root)?.join("HEAD")).ok()?;
    let head = head.trim();
    Some(match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => branch.to_string(),
        None => head.chars().take(7).collect(),
    })
}

fn folder(root: &Path) -> Folder {
    let exists = root.is_dir() || crate::remote::is_remote(root);
    let git = exists && super::git_dir(root).is_some();
    Folder { exists, git, branch: git.then(|| branch_of(root)).flatten() }
}

pub struct StartScreen {
    search: Entity<InputState>,
    rows: Vec<model::StartRow>,
    folders: HashMap<PathBuf, Folder>,
    hovered: Option<PathBuf>,
    /// The row of the shown ones the arrow keys are on: Enter opens it.
    selected: Option<usize>,
    list_scroll: ScrollHandle,
    menu: Option<(Entity<Menu>, Subscription)>,
    focus: FocusHandle,
    _events: Subscription,
}

impl EventEmitter<StartEvent> for StartScreen {}

impl Focusable for StartScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl StartScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a project"));
        let events = cx.subscribe(&search, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                // A search starts on its first match.
                this.selected = (!this.query(cx).is_empty()).then_some(0);
                this.list_scroll.scroll_to_item(0);
                cx.notify();
            }
            InputEvent::PressEnter { secondary, .. } => this.open_selected(*secondary, cx),
            _ => {}
        });
        Self {
            search,
            rows: Vec::new(),
            folders: HashMap::new(),
            hovered: None,
            selected: None,
            list_scroll: ScrollHandle::new(),
            menu: None,
            focus: cx.focus_handle(),
            _events: events,
        }
    }

    /// The recent projects changed: list them again and read their folders.
    pub fn set_rows(&mut self, rows: Vec<model::StartRow>, cx: &mut Context<Self>) {
        self.folders = rows.iter().map(|row| (row.path.clone(), folder(&row.path))).collect();
        self.rows = rows;
        self.selected = self.selected.filter(|ix| *ix < self.shown_rows(cx).len());
        cx.notify();
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_string()
    }

    fn shown_rows(&self, cx: &App) -> Vec<&model::StartRow> {
        let query = self.query(cx);
        self.rows.iter().filter(|row| query.is_empty() || model::matches_project(&name_of(&row.path), &row.path, &query)).collect()
    }

    /// Move the selection one row down or up the shown ones (from none, Down
    /// takes the first and Up the last).
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.shown_rows(cx).len();
        let Some(last) = count.checked_sub(1) else { return };
        let ix = match (self.selected, down) {
            (Some(ix), true) => (ix + 1).min(last),
            (Some(ix), false) => ix.saturating_sub(1),
            (None, true) => 0,
            (None, false) => last,
        };
        self.selected = Some(ix);
        self.list_scroll.scroll_to_item(ix);
        cx.notify();
    }

    /// Enter: open the selected row (the first when none is), in a new
    /// window with Ctrl; a folder that moved asks where it is now.
    fn open_selected(&mut self, new_window: bool, cx: &mut Context<Self>) {
        let Some(row) = self.shown_rows(cx).get(self.selected.unwrap_or(0)).map(|row| row.path.clone()) else { return };
        let missing = self.folders.get(&row).is_some_and(|folder| !folder.exists);
        cx.emit(match (missing, new_window) {
            (true, _) => StartEvent::Locate(row),
            (false, true) => StartEvent::NewWindow(row),
            (false, false) => StartEvent::Open(row),
        });
    }

    fn open_menu(&mut self, path: PathBuf, position: Point<Pixels>, pinned: bool, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let send = move |event: fn(PathBuf) -> StartEvent, path: PathBuf| {
            let this = this.clone();
            move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |_, cx| cx.emit(event(path.clone())));
            }
        };
        let reveal = path.clone();
        let copy = path.clone();
        let items = vec![
            MenuItem::new("Open").icon(IconName::FolderOpen).kbd("Enter").on_select(send(StartEvent::Open, path.clone())),
            MenuItem::new("Open in a new window")
                .icon(IconName::ExternalLink)
                .kbd(crate::actions::keys_name(crate::actions::secondary!("enter")))
                .on_select(send(StartEvent::NewWindow, path.clone())),
            MenuItem::new(if pinned { "Unpin" } else { "Pin to the top" })
                .icon(IconName::Star)
                .on_select(send(StartEvent::TogglePin, path.clone())),
            MenuItem::separator(),
            MenuItem::new(if cfg!(windows) {
                "Show in File Explorer"
            } else if cfg!(target_os = "macos") {
                "Show in Finder"
            } else {
                "Show in Files"
            })
            .icon(IconName::FolderOpen)
            .on_select(move |_, cx| cx.reveal_path(&reveal)),
            MenuItem::new("Copy path")
                .icon(IconName::Copy)
                .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.display().to_string()))),
            MenuItem::separator(),
            MenuItem::new("Remove from recent").icon(IconName::X).detail("keeps the folder").on_select(send(StartEvent::Remove, path)),
        ];
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopLeft, window, cx));
        let events = cx.subscribe(&menu, |this, _, event: &MenuEvent, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, events));
        cx.notify();
    }

    fn render_left(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let connected = crate::ai::providers::connected(cx).len();
        let action = |id: &'static str,
                      tile_bg: Hsla,
                      icon: AnyElement,
                      title: &'static str,
                      sub: &'static str,
                      keys: Option<&'static str>,
                      event: fn() -> StartEvent| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(12.))
                .py(px(10.))
                .px(px(12.))
                .rounded(px(9.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(event())))
                .child(ui::tile(32., 8., tile_bg, icon))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div().text_size(px(13.5)).line_height(px(16.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title),
                        )
                        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(sub)),
                )
                .children(keys.map(|keys| ui::kbd(keys, &t)))
        };
        let also = |id: &'static str, icon: IconName, icon_size: f32, text: &'static str, right: Option<AnyElement>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(8.))
                .px(px(12.))
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .child(Icon::new(icon).size(px(icon_size)).text_color(t.text_secondary))
                .child(div().flex_1().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_secondary).child(text))
                .children(right)
        };
        let link = |id: &'static str, mark: &'static str, text: &'static str, url: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .hover(|this| this.opacity(0.8))
                .on_click(move |_, _, cx| cx.open_url(url))
                .child(ui::mark(mark, 14., t.text_muted))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(text))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(420.))
            .h_full()
            .pt(px(56.))
            .pr(px(36.))
            .pb(px(24.))
            .pl(px(56.))
            .bg(t.chrome_bg)
            .border_r_1()
            .border_color(t.border_subtle)
            .child(
                div().flex().items_center().gap(px(12.)).child(kit::dove_tile(44., 11., 24.29, &t)).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(20.))
                                .line_height(px(24.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child("Dove"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .text_color(t.text_muted)
                                .child(concat!(env!("CARGO_PKG_VERSION"), " · open source")),
                        ),
                ),
            )
            .child(div().h(px(36.)))
            .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child("Start"))
            .child(div().h(px(6.)))
            .child(action(
                "start-open",
                with_alpha(t.blue, 0x2e),
                Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.blue).into_any_element(),
                "Open a folder",
                "Any folder on this computer",
                Some(concat!(crate::actions::secondary_name!(), " O")),
                || StartEvent::PickFolder,
            ))
            .child(action(
                "start-clone",
                with_alpha(t.text, 0x2e),
                ui::mark(ui::GITHUB_MARK, 14., t.text).into_any_element(),
                "Clone from GitHub",
                "Paste a link",
                None,
                || StartEvent::Clone,
            ))
            .child(action(
                "start-new",
                with_alpha(t.green, 0x2e),
                Icon::new(IconName::Plus).size(px(15.)).text_color(t.green).into_any_element(),
                "New project",
                "Empty, or from a starter",
                Some(concat!(crate::actions::secondary_name!(), " Alt N")),
                || StartEvent::NewProject,
            ))
            .child(div().h(px(24.)))
            .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child("Also"))
            .child(div().h(px(6.)))
            .child(
                also("start-bring", IconName::ArrowDown, 12., "Bring settings from VS Code or Cursor", None)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(StartEvent::Bring))),
            )
            .child(
                also(
                    "start-settings",
                    IconName::Settings,
                    19.,
                    "Settings",
                    Some(ui::kbd(concat!(crate::actions::secondary_name!(), " ,"), &t).into_any_element()),
                )
                .on_click(cx.listener(|_, _, _, cx| cx.emit(StartEvent::Settings(Page::General)))),
            )
            .child(
                also(
                    "start-ai",
                    IconName::Sparkles,
                    13.,
                    "AI and models",
                    Some(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(t.text_muted)
                            .child(format!("{connected} connected"))
                            .into_any_element(),
                    ),
                )
                .on_click(cx.listener(|_, _, _, cx| cx.emit(StartEvent::Settings(Page::Ai)))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(link("start-github", ui::GITHUB_MARK, "GitHub", crate::pages::settings::about::GITHUB))
                    .child(link("start-discord", ui::DISCORD_MARK, "Discord", crate::pages::settings::about::DISCORD))
                    .child(
                        div()
                            .id("start-license")
                            .cursor_pointer()
                            .hover(|this| this.opacity(0.8))
                            .on_click(|_, _, cx| cx.open_url(crate::pages::settings::about::LICENSE))
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .text_color(t.text_faint)
                            .child("Apache-2.0 license"),
                    ),
            )
    }

    fn render_row(&self, row: &model::StartRow, ix: usize, selected: bool, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let name = name_of(&row.path);
        let folder = self.folders.get(&row.path).cloned().unwrap_or(Folder { exists: true, git: false, branch: None });
        let hovered = self.hovered.as_ref().is_some_and(|hovered| dove_os::paths::same_path(hovered, &row.path));
        let letter: SharedString = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into();
        let hue = t.avatars[model::hue(&name, t.avatars.len())];
        let now = super::status::now_secs();
        let path = row.path.clone();
        let (open_path, menu_path, hover_path) = (path.clone(), path.clone(), path.clone());
        let pinned = row.pinned;
        let missing = !folder.exists;
        let right: AnyElement = if missing {
            let (locate, remove) = (path.clone(), path.clone());
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow))
                        .child(div().text_size(px(12.)).text_color(t.yellow).child("Can't find this folder")),
                )
                .child(
                    ui::outline_btn(("start-locate", ix), "Locate…", None, t)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(StartEvent::Locate(locate.clone())))),
                )
                .child(
                    ui::outline_btn(("start-remove", ix), "Remove", None, t)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(StartEvent::Remove(remove.clone())))),
                )
                .into_any_element()
        } else if hovered {
            let (window_path, open) = (path.clone(), path.clone());
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    ui::outline_btn(("start-new-window", ix), "New window", None, t)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(StartEvent::NewWindow(window_path.clone())))),
                )
                .child(
                    ui::light_btn(("start-row-open", ix), "Open", None, t)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(StartEvent::Open(open.clone())))),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(16.))
                .map(|this| match (&folder.branch, folder.git) {
                    (Some(branch), _) => this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(branch.clone())),
                    ),
                    (None, false) => this.child(div().text_size(px(12.)).text_color(t.text_faint).child("no git")),
                    (None, true) => this,
                })
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .w(px(90.))
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(row.opened.map(|opened| ago(seconds_since(opened, now))).unwrap_or_default()),
                )
                .into_any_element()
        };
        div()
            .id(("start-row", ix))
            .role(gpui_kit::accesskit::Role::ListItem)
            .aria_label(name.clone())
            .aria_selected(selected)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .h(px(56.))
            .px(px(10.))
            .rounded(px(9.))
            .when(hovered || selected, |this| this.bg(t.surface_subtle))
            // The row the keys are on is ringed in the accent, as keyboard
            // focus is (a border: the list clips a ring's shadow).
            .border_2()
            .border_color(if selected { t.accent } else { gpui_kit::transparent_black() })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered = Some(hover_path.clone());
                } else if this.hovered.as_ref().is_some_and(|known| *known == hover_path) {
                    this.hovered = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.selected = Some(ix);
                cx.notify();
                if event.click_count() >= 2 && !missing {
                    cx.emit(StartEvent::Open(open_path.clone()));
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(menu_path.clone(), event.position, pinned, window, cx)
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(7.))
                    .bg(hue)
                    .when(missing, |this| this.opacity(0.4))
                    .child(
                        div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(crate::theme::on_color(hue)).child(letter),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .line_height(px(16.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if missing { t.text_muted } else { t.text })
                                    .child(name),
                            )
                            .when(pinned, |this| this.child(ui::mark(ui::STAR, 14., t.yellow))),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .line_height(px(15.))
                            .text_color(t.text_muted)
                            .child(row.path.display().to_string()),
                    ),
            )
            .child(right)
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(ui::tile(32., 8., t.surface_subtle, Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.text_secondary)))
            .child(
                div()
                    .text_size(px(13.5))
                    .line_height(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("No recent projects yet"),
            )
            .child(
                div()
                    .w(px(320.))
                    .text_center()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(t.text_muted)
                    .child("Projects you open show up here, with their branch and when you last worked in them."),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(6.))
                    .child(
                        ui::blue_btn("start-empty-open", "Open a folder", Some(IconName::FolderOpen), &t)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(StartEvent::PickFolder))),
                    )
                    .child(
                        div()
                            .id("start-empty-clone")
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .py(px(3.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(t.border_strong)
                            .cursor_pointer()
                            .hover(|this| this.bg(t.surface_hover))
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .text_color(t.text)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(StartEvent::Clone)))
                            .child(ui::mark(ui::GITHUB_MARK, 13., t.text))
                            .child("Clone from GitHub"),
                    )
                    .child(
                        ui::outline_btn("start-empty-new", "New project", Some(IconName::Plus), &t)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(StartEvent::NewProject))),
                    ),
            )
    }

    fn render_right(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let query = self.query(cx);
        let total = self.rows.len();
        let base = div().flex_1().min_w_0().h_full().flex().flex_col().pt(px(56.)).pr(px(64.)).pb(px(24.)).pl(px(56.));
        if total == 0 {
            return base.child(self.render_empty(cx));
        }
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let shown = self.shown_rows(cx);
        let count = shown.len();
        let rows: Vec<Stateful<Div>> =
            shown.into_iter().enumerate().map(|(ix, row)| self.render_row(row, ix, self.selected == Some(ix), &t, cx)).collect();
        let searching = !query.is_empty();
        base.child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_size(px(20.))
                        .line_height(px(24.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child("Recent projects"),
                )
                .child(div().text_size(px(14.)).line_height(px(17.)).text_color(t.text_muted).child(total.to_string()))
                .child(div().flex_1())
                .child(
                    ui::field_frame(focused, false, &t)
                        .w(px(280.))
                        .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                        .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5))))
                        .child(if searching {
                            div().text_size(px(11.5)).text_color(t.text_muted).child(format!("{count} of {total}"))
                        } else {
                            ui::kbd(concat!(crate::actions::secondary_name!(), " F"), &t)
                        }),
                ),
        )
        .child(div().h(px(6.)))
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(15.))
                .text_color(t.text_muted)
                .child("Pinned first, then the latest. Double-click or Enter opens; drag a folder anywhere to add it."),
        )
        .child(div().h(px(20.)))
        .child(
            div()
                .id("start-list")
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_shrink(1.)
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.list_scroll)
                .children(rows),
        )
        .when(searching, |this| {
            this.child(div().h(px(12.))).child(
                div()
                    .id("start-not-here")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(10.))
                    .px(px(12.))
                    .rounded(px(9.))
                    .border_1()
                    .border_dashed()
                    .border_color(t.border_default)
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(StartEvent::PickFolder)))
                    .child(Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.text_secondary))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.5))
                            .text_color(t.text_secondary)
                            .child(format!("Not here? Open a folder named {query}…")),
                    )
                    .child(ui::kbd(concat!(crate::actions::secondary_name!(), " O"), &t)),
            )
        })
        .child(div().flex_1().min_h(px(16.)))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .h(px(64.))
                .rounded(px(10.))
                .border_1()
                .border_dashed()
                .border_color(t.border_default)
                .child(Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.text_muted))
                .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Drop a folder here to open it")),
        )
    }
}

/// A project's name: its folder's.
pub fn name_of(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

impl Render for StartScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let search = self.search.clone();
        let focus = self.focus.clone();
        div()
            .id("start-screen")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .size_full()
            .bg(t.panel_bg)
            // ↑↓ move through Recent from Find too (its field's own moves
            // are only to the line's ends).
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(true, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                let secondary = keys.modifiers.control || keys.modifiers.platform;
                let plain = !keys.modifiers.shift && !keys.modifiers.alt;
                if keys.key == "f" && secondary && plain {
                    search.update(cx, |field, cx| field.focus(window, cx));
                    cx.stop_propagation();
                    return;
                }
                if keys.key == "escape" && !secondary && plain && this.menu.is_none() {
                    cx.emit(StartEvent::Back);
                    cx.stop_propagation();
                    return;
                }
                // The rest only with the screen itself focused: Find's field
                // sends its Enter as PressEnter.
                if !focus.is_focused(window) || !plain {
                    return;
                }
                match keys.key.as_str() {
                    "down" | "up" if !secondary => this.step(keys.key == "down", cx),
                    "enter" => this.open_selected(secondary, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(self.render_left(cx))
            .child(self.render_right(window, cx))
            .children(self.menu.as_ref().map(|(menu, _)| kit::menu_overlay(menu, cx)))
    }
}
