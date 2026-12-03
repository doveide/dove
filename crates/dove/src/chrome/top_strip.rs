//! The top strip: the dove mark (the button for dove's menu), the breadcrumb
//! path of the focused file, optional extra controls (the run configuration,
//! Run and Test), the layout buttons, the notification bell, the caption
//! buttons, and window dragging. It has no background of its own; it sits on
//! the translucent window.
//!
//! In the Compact layout ([`CompactStrip`]) it is a title bar instead: the
//! mark, the window's menu bar where the system has none, Back and Forward
//! beside the search box in the middle, then the run controls, a button per
//! dock and Settings. The path is the file pane's own there, and the bell
//! is in the status bar.
//!
//! Folder crumbs are buttons: clicking one reports its index and on-screen
//! bounds through [`TopStripInfo::on_crumb`], so the workspace can open a
//! [`PathPopover`](super::path_popover::PathPopover) anchored under it.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::base::{Transition, transition};
use gpui_kit::component::{
    Disableable as _, Icon, InteractiveElementExt as _, Sizable as _,
    badge::Badge,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
    window_corner_radii,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{
        GoBack, GoForward, OpenSettings, SplitDown, SplitRight, TestProject, ToggleLeftDock, ToggleRightDock,
        ToggleTerminalDock,
    },
    app_menu, motion,
    panes::{build, file_icon},
    project::{Notice, NoticeLevel},
    theme::{Tokens, tokens},
};

/// The strip's rhythm: neighbours in the strip sit this far apart. The
/// window's rem is the UI font size, so spacing is spelled in pixels.
const GAP: Pixels = px(8.);
/// Left inset of the mark tile.
const LEFT_PAD: Pixels = px(16.);
/// Where macOS puts the close button of a dove window: on the strip's left
/// inset, centred in its 40px height (the buttons are 14px tall).
pub(crate) const TRAFFIC_LIGHTS: Point<Pixels> = point(LEFT_PAD, px(13.));
/// The mark tile's inset beside macOS's window buttons: past the three 14px
/// buttons, 9px apart (macOS 26 and later; 6px before), from
/// `TRAFFIC_LIGHTS`, and a 14px gap.
const TRAFFIC_LIGHTS_PAD: Pixels = px(16. + 3. * 14. + 2. * 9. + 14.);
/// The brand tile and the bird inside it.
const MARK_TILE: Pixels = px(20.);
const MARK_RADIUS: Pixels = px(6.);
/// Extra space after the tile, on top of the gaps, before the first crumb.
const MARK_TRAIL: Pixels = px(6.);
/// Breadcrumb separators.
const CHEVRON: Pixels = px(12.);
/// The layout buttons and the bell.
const BUTTON_SIZE: Pixels = px(26.);
const BUTTON_RADIUS: Pixels = px(7.);
const BUTTON_ICON: Pixels = px(15.);
/// Extra space between the bell and the caption buttons, on top of the gaps.
const CAPTION_LEAD: Pixels = px(6.);
/// The same, and the space before the bell, beside extra controls.
const CONTEXT_LEAD: Pixels = px(4.);
/// The run configuration pill: 4px × 10px × 4px × 8px around 15px lines,
/// in a 1px stroke; Run is the same without the stroke.
const PILL_HEIGHT: Pixels = px(25.);
const RUN_HEIGHT: Pixels = px(23.);
const PILL_RADIUS: Pixels = px(9.);
/// The Compact strip's search box: as wide as this while there is room.
const SEARCH_WIDTH: Pixels = px(420.);
const SEARCH_MIN_WIDTH: Pixels = px(120.);
/// Caption buttons span the strip's height.
const CAPTION_WIDTH: Pixels = px(46.);

/// Hover and selection fades of a crumb.
const CRUMB_FADE: Duration = Duration::from_millis(140);
/// Height and corner radius of a crumb's pill.
const CRUMB_HEIGHT: Pixels = px(22.);
const CRUMB_RADIUS: Pixels = px(6.);
/// Horizontal padding of a crumb's pill. It is cancelled by an equal negative
/// margin, so the pill grows into the gaps and the labels keep the strip's
/// 8px rhythm.
const CRUMB_PAD: Pixels = px(10.);

/// One breadcrumb segment.
#[derive(Clone, Debug)]
pub struct Crumb {
    pub label: SharedString,
    pub path: PathBuf,
    pub is_dir: bool,
    /// Drawn with the accent pill, e.g. while its path popover is open.
    pub selected: bool,
}

/// The crumbs for `file` inside the project at `root`: the project name, then
/// each folder down to the file, then the file. Without a file (or for a file
/// outside `root`) the project comes first and the file, if any, last.
pub fn crumbs_for(root: &Path, file: Option<&Path>) -> Vec<Crumb> {
    let project_label = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned());
    // A project on a remote host: the host comes first.
    let mut crumbs: Vec<Crumb> = crate::remote::host_crumb(root).into_iter().collect();
    crumbs.push(Crumb {
        label: project_label.into(),
        path: root.to_path_buf(),
        is_dir: true,
        selected: false,
    });
    let Some(file) = file else {
        return crumbs;
    };
    if let Ok(relative) = file.strip_prefix(root)
        && let Some(parent) = relative.parent()
    {
        let mut path = root.to_path_buf();
        for component in parent.components() {
            path.push(component);
            crumbs.push(Crumb {
                label: component.as_os_str().to_string_lossy().into_owned().into(),
                path: path.clone(),
                is_dir: true,
                selected: false,
            });
        }
    }
    if let Some(name) = file.file_name() {
        crumbs.push(Crumb {
            label: name.to_string_lossy().into_owned().into(),
            path: file.to_path_buf(),
            is_dir: false,
            selected: false,
        });
    }
    crumbs
}

/// What the top strip shows.
pub struct TopStripInfo {
    pub crumbs: Vec<Crumb>,
    pub notices: Vec<Notice>,
    pub unread: usize,
    /// Called when the bell menu opens, to mark notices read.
    pub on_bell: Rc<dyn Fn(&mut App)>,
    pub on_clear: Rc<dyn Fn(&mut App)>,
    /// A folder crumb was clicked: its index in `crumbs` and its bounds in
    /// window coordinates.
    pub on_crumb: Rc<dyn Fn(usize, Bounds<Pixels>, &mut Window, &mut App)>,
    /// Extra controls placed before the layout buttons (which they stand in
    /// for: see [`run_controls`]).
    pub right: Vec<AnyElement>,
    /// Show the split buttons (the workspace has a dock to split).
    pub layout_buttons: bool,
    /// The Compact layout's title bar, in place of the path and the bell.
    pub compact: Option<CompactStrip>,
}

/// What the Compact layout's title bar shows.
pub struct CompactStrip {
    /// The window's menu bar, where the system has none (`crate::app_menu`).
    pub menu: Option<AnyElement>,
    /// Whether Back and Forward have a file to go to.
    pub back: bool,
    pub forward: bool,
    /// The search box's label (the project), `None` for no box.
    pub search: Option<SharedString>,
    /// The open sheet's live input, shown in the box in place of the label.
    pub input: Option<AnyElement>,
    /// A click on the box, while no sheet is open.
    pub on_search: Rc<dyn Fn(&mut Window, &mut App)>,
    /// Show the dock buttons (a project is open).
    pub docks: bool,
}

#[derive(IntoElement)]
pub struct TopStrip {
    info: TopStripInfo,
    /// Drawn between the mark and the crumbs (the project pills).
    leading: Option<AnyElement>,
}

impl TopStrip {
    pub fn new(info: TopStripInfo) -> Self {
        Self { info, leading: None }
    }

    /// Put `element` between the mark and the crumbs.
    pub fn leading(mut self, element: Option<AnyElement>) -> Self {
        self.leading = element;
        self
    }
}

/// The mark is drawn ink-on-cream in Dusk and cream-on-ink in Ivory: the tile
/// takes the text colour, so the bird uses the other theme's mark.
fn tile_mark(t: &Tokens) -> &'static str {
    if t.dark {
        "brand/dove-mark-ink.png"
    } else {
        "brand/dove-mark-cream.png"
    }
}

/// The dove mark, the button for dove's menu ([`app_menu::mark_menu`];
/// `menu_bar`: dove's menus are in a menu bar beside it). The tile stays
/// where it was: the button grows into the gaps around it.
fn mark(t: &Tokens, menu_bar: bool, window: &mut Window, cx: &mut App) -> impl IntoElement {
    // The menu takes focus on the press that opens it, so what had focus is
    // noted first (capture runs before the trigger's own handler) for its
    // items to act there, and forgotten when it closes.
    let button = window.use_keyed_state("top-strip-mark-button", cx, |_, cx| cx.focus_handle()).read(cx).clone();
    let before = window.use_keyed_state("top-strip-mark-focus", cx, |_, _| None::<FocusHandle>);
    let (note, forget) = (before.clone(), before.clone());
    div()
        .flex_none()
        .mx(-(BUTTON_SIZE - MARK_TILE) * 0.5)
        .capture_any_mouse_down(move |event, window, cx| {
            if event.button == MouseButton::Left {
                let focused = window.focused(cx);
                note.update(cx, |before, _| *before = focused);
            }
        })
        .child(
            Button::new("dove-mark")
                .track_focus(&button)
                .ghost()
                .rounded(BUTTON_RADIUS)
                .w(BUTTON_SIZE)
                .h(BUTTON_SIZE)
                .p_0()
                .tooltip("Menu")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(MARK_TILE)
                        .rounded(MARK_RADIUS)
                        .bg(t.text)
                        .child(img(tile_mark(t)).w(px(14.)).h(px(13.2))),
                )
                .dropdown_menu(move |menu, window, cx| {
                    let focused = before.read(cx).clone();
                    app_menu::mark_menu(menu, focused, &button, menu_bar, window, cx)
                })
                .on_open_change(move |open, _, cx| {
                    if !open {
                        forget.update(cx, |before, _| *before = None);
                    }
                }),
        )
}

/// A 26px ghost button with a 15px icon in the secondary ink.
fn strip_button(id: &'static str, icon: IconName, tooltip: &'static str, t: &Tokens) -> Button {
    // The icon goes in as a child: `Button::icon` sizes it from the button.
    Button::new(id)
        .ghost()
        .rounded(BUTTON_RADIUS)
        .w(BUTTON_SIZE)
        .h(BUTTON_SIZE)
        .p_0()
        .tooltip(tooltip)
        .child(Icon::new(icon).size(BUTTON_ICON).text_color(t.text_secondary))
}

fn layout_button(
    id: &'static str,
    icon: IconName,
    tooltip: &'static str,
    action: impl Action,
    t: &Tokens,
) -> Button {
    let action: Box<dyn Action> = Box::new(action);
    strip_button(id, icon, tooltip, t)
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

/// A strip button that runs `action` and names its shortcut in the tooltip.
fn action_button(id: &'static str, icon: IconName, label: &'static str, action: impl Action, t: &Tokens) -> Button {
    let run = action.boxed_clone();
    strip_button(id, icon, label, t)
        .tooltip_with_action(label, &action, None)
        .on_click(move |_, window, cx| window.dispatch_action(run.boxed_clone(), cx))
}

/// The search box in the middle of the Compact strip: the project's name,
/// or the open sheet's input. Its width gives way before the sides do.
fn search_box(strip: &mut CompactStrip, t: &Tokens) -> Option<Stateful<Div>> {
    let label = strip.search.take()?;
    let input = strip.input.take();
    let open = input.is_some();
    let on_search = strip.on_search.clone();
    Some(
        h_flex()
            .id("top-strip-search")
            .w(SEARCH_WIDTH)
            .min_w(SEARCH_MIN_WIDTH)
            .flex_shrink(1.)
            .h(BUTTON_SIZE)
            .px(px(10.))
            .gap(px(6.))
            .rounded(BUTTON_RADIUS)
            .border_1()
            .border_color(if open { t.accent_border } else { t.border_strong })
            .bg(t.well_bg)
            .when(!open, |this| this.justify_center())
            .child(Icon::new(IconName::Search).size(px(13.)).flex_none().text_color(t.text_muted))
            .map(|this| match input {
                Some(input) => this.child(div().flex_1().min_w_0().child(input)),
                None => this
                    .cursor_pointer()
                    .text_size(t.row_size)
                    .text_color(t.text_secondary)
                    .child(div().min_w_0().truncate().child(label))
                    .on_click(move |_, window, cx| on_search(window, cx)),
            }),
    )
}

/// The bell with its menu of notices, opening from `anchor`.
pub(crate) fn bell(
    notices: Rc<Vec<Notice>>,
    unread: usize,
    on_bell: Rc<dyn Fn(&mut App)>,
    on_clear: Rc<dyn Fn(&mut App)>,
    anchor: Anchor,
    t: &Tokens,
) -> impl IntoElement + use<> {
    Badge::new().count(unread).max(99).child(
        strip_button("bell", IconName::Bell, "Notifications", t)
            .dropdown_menu(move |menu, _, cx| {
                on_bell(cx);
                let t = tokens(cx);
                let mut menu = menu.min_w(px(320.)).max_h(px(400.)).scrollable(true);
                if notices.is_empty() {
                    return menu.label("No notifications");
                }
                for notice in notices.iter().rev() {
                    let (icon, color) = match notice.level {
                        NoticeLevel::Info => (IconName::Info, t.text_secondary),
                        NoticeLevel::Success => (IconName::CircleCheck, t.git_added),
                        NoticeLevel::Error => (IconName::CircleAlert, t.danger),
                    };
                    let text = notice.text.clone();
                    menu = menu.item(PopupMenuItem::element(move |_, _| {
                        // Long notices wrap instead of being cut off.
                        h_flex()
                            .items_start()
                            .py(px(5.))
                            .gap(px(8.))
                            .max_w(px(420.))
                            .child(div().pt(px(2.)).child(Icon::new(icon).small().text_color(color)))
                            .child(div().flex_1().min_w_0().whitespace_normal().child(text.clone()))
                    }));
                }
                let on_clear = on_clear.clone();
                menu.separator().item(
                    PopupMenuItem::new("Clear notifications")
                        .icon(IconName::Trash)
                        .on_click(move |_, _, cx| on_clear(cx)),
                )
            })
            .anchor(anchor),
    )
}

/// The run controls: the run configuration pill (the build system's icon,
/// the target, its configuration and the toolchain; a menu of targets and
/// configurations), Run (F5: build and debug; Ctrl+F5 runs without the
/// debugger), and Test when the folder has a build system. While a debug
/// session runs, `debugging` ("Debugging", "Building") takes Run's place.
/// Empty when there is neither.
pub fn run_controls(
    labels: Option<&build::RunLabels>,
    test: bool,
    debugging: Option<SharedString>,
    t: &Tokens,
) -> Vec<AnyElement> {
    let mut controls = Vec::new();
    if let Some(labels) = labels {
        let config = h_flex()
            .gap(px(7.))
            .child(file_icon(&labels.manifest, t.text_secondary, t).size(px(14.)).flex_none())
            .child(
                div()
                    .text_size(t.row_size)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(labels.target.clone()),
            )
            .when_some(labels.config.clone(), |this, config| {
                this.child(div().text_size(px(12.)).text_color(t.text_secondary).child(config))
            })
            .when_some(labels.toolchain.clone(), |this, toolchain| {
                this.child(div().text_size(px(12.)).text_color(t.text_muted).child(toolchain))
            })
            .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted));
        controls.push(
            Button::new("run-config")
                .ghost()
                .rounded(PILL_RADIUS)
                .h(PILL_HEIGHT)
                .pl(px(8.))
                .pr(px(10.))
                .py_0()
                .bg(t.pill_bg)
                .border_1()
                .border_color(t.border)
                .tooltip("Run configuration")
                .child(config)
                .dropdown_menu(|menu, _, cx| build::run_menu(menu.min_w(px(220.)), cx))
                .anchor(Anchor::TopRight)
                .into_any_element(),
        );
        let tooltip = labels.run_tooltip.clone();
        controls.push(match debugging {
            Some(state) => h_flex()
                .id("debugging")
                .flex_none()
                .h(RUN_HEIGHT)
                .px(px(10.))
                .gap(px(6.))
                .rounded(PILL_RADIUS)
                .bg(t.warning.opacity(0.14))
                .cursor_pointer()
                .hover(|style| style.opacity(0.85))
                .child(div().flex_none().size(px(7.)).rounded_full().bg(t.warning))
                .child(
                    div()
                        .text_size(t.row_size)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.warning)
                        .child(state),
                )
                .tooltip(|window, cx| Tooltip::new("Show the debugger (Shift+F5 stops)").build(window, cx))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::panes::debug::ShowDebug), cx))
                .into_any_element(),
            None => h_flex()
                .id("run")
                .flex_none()
                .h(RUN_HEIGHT)
                .px(px(10.))
                .gap(px(6.))
                .rounded(PILL_RADIUS)
                .bg(t.primary)
                .cursor_pointer()
                .hover(|style| style.opacity(0.9))
                .active(|style| style.opacity(0.8))
                .child(Icon::new(IconName::Play).size(px(13.)).text_color(t.on_primary))
                .child(
                    div()
                        .text_size(t.row_size)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.on_primary)
                        .child("Run"),
                )
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.on_primary.opacity(0.667))
                        .child("F5"),
                )
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(crate::panes::debug::StartDebugging), cx)
                })
                .into_any_element(),
        });
    }
    if test {
        controls.push(
            layout_button("test", IconName::FlaskConical, concat!("Test (", crate::actions::secondary_name!(), "+Shift+T)"), TestProject, t).into_any_element(),
        );
    }
    controls
}

/// A window caption button.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Caption {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Caption {
    fn id(self) -> &'static str {
        match self {
            Caption::Minimize => "minimize",
            Caption::Maximize => "maximize",
            Caption::Restore => "restore",
            Caption::Close => "close",
        }
    }

    /// The glyph and its box: the square is drawn smaller so its outline
    /// matches the dash and the cross.
    fn icon(self) -> (IconName, Pixels) {
        match self {
            Caption::Minimize => (IconName::Minus, px(16.)),
            Caption::Maximize => (IconName::Square, px(13.)),
            Caption::Restore => (IconName::Copy, px(13.)),
            Caption::Close => (IconName::X, px(16.)),
        }
    }

    fn area(self) -> WindowControlArea {
        match self {
            Caption::Minimize => WindowControlArea::Min,
            Caption::Maximize | Caption::Restore => WindowControlArea::Max,
            Caption::Close => WindowControlArea::Close,
        }
    }

    fn render(self, corner: Pixels, t: &Tokens) -> Stateful<Div> {
        let close = self == Caption::Close;
        let (hover_bg, hover_fg) = if close {
            (t.danger, t.on_primary)
        } else {
            (t.hover_bg, t.text)
        };
        let (icon, size) = self.icon();
        div()
            .id(self.id())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(CAPTION_WIDTH)
            .h_full()
            .text_color(t.text_secondary)
            // The close button sits in the window's top-right corner.
            .when(close, |this| this.rounded_tr(corner))
            .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
            .active(move |style| style.bg(hover_bg.opacity(0.8)).text_color(hover_fg))
            // Windows hit-tests the areas itself; Linux needs the clicks.
            .when(cfg!(target_os = "windows"), |this| this.window_control_area(self.area()))
            .when(cfg!(target_os = "linux"), |this| {
                this.on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    match self {
                        Caption::Minimize => window.minimize_window(),
                        Caption::Maximize | Caption::Restore => window.zoom_window(),
                        Caption::Close => window.remove_window(),
                    }
                })
            })
            .child(Icon::new(icon).size(size))
    }
}

/// Minimize, maximize/restore and close, where this window draws its own:
/// not on macOS or the web, and on Linux only when client-side decorated.
pub(crate) fn caption_buttons(window: &Window, cx: &App, t: &Tokens) -> Option<Div> {
    if cfg!(target_os = "macos") || cfg!(target_family = "wasm") {
        return None;
    }
    if cfg!(target_os = "linux") && !matches!(window.window_decorations(), Decorations::Client { .. }) {
        return None;
    }
    let supported = window.window_controls();
    let corner = window_corner_radii(window, cx).top_right;
    let maximize = if window.is_maximized() {
        Caption::Restore
    } else {
        Caption::Maximize
    };
    Some(
        h_flex()
            .flex_none()
            .h_full()
            .gap(GAP)
            .when(supported.minimize, |this| this.child(Caption::Minimize.render(corner, t)))
            .when(supported.maximize, |this| this.child(maximize.render(corner, t)))
            .child(Caption::Close.render(corner, t)),
    )
}

/// A title bar's own window moves, beyond the `WindowControlArea::Drag` its
/// empty space marks for Windows: double-click to zoom (Linux, macOS), and
/// a press then a move starts a window move where the platform doesn't
/// hit-test (the drag state keyed by `key`, one per bar).
pub(crate) fn window_moves(bar: Stateful<Div>, key: &'static str, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let drag = window.use_keyed_state(key, cx, |_, _| false);
    bar.when(cfg!(target_os = "linux"), |this| this.on_double_click(|_, window, _| window.zoom_window()))
        .when(cfg!(target_os = "macos"), |this| this.on_double_click(|_, window, _| window.titlebar_double_click()))
        .on_mouse_down_out({
            let drag = drag.clone();
            move |_, _, cx| drag.update(cx, |pressed, _| *pressed = false)
        })
        .on_mouse_down(MouseButton::Left, {
            let drag = drag.clone();
            move |_, _, cx| drag.update(cx, |pressed, _| *pressed = true)
        })
        .on_mouse_up(MouseButton::Left, {
            let drag = drag.clone();
            move |_, _, cx| drag.update(cx, |pressed, _| *pressed = false)
        })
        .on_mouse_move(move |_, window, cx| {
            if *drag.read(cx) {
                drag.update(cx, |pressed, _| *pressed = false);
                window.start_window_move();
            }
        })
}

/// The left inset of a title bar's content: clear of the window buttons on
/// macOS (which hides them in full screen), else `LEFT_PAD`.
pub(crate) fn leading_inset(window: &Window) -> Pixels {
    if cfg!(target_os = "macos") && !window.is_fullscreen() {
        TRAFFIC_LIGHTS_PAD
    } else {
        LEFT_PAD
    }
}

fn render_crumb(
    ix: usize,
    crumb: Crumb,
    last: bool,
    on_crumb: &Rc<dyn Fn(usize, Bounds<Pixels>, &mut Window, &mut App)>,
    t: &Tokens,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let base_color = if last { t.text } else { t.text_muted };
    let label = div()
        .relative()
        .whitespace_nowrap()
        .text_size(t.row_size)
        .when(last || crumb.selected, |this| this.font_weight(FontWeight::MEDIUM))
        .child(crumb.label);
    if !crumb.is_dir {
        return label.text_color(base_color).into_any_element();
    }

    let hovered = window.use_keyed_state(("top-strip-crumb-hover", ix), cx, |_, _| false);
    let fade = Transition::new(motion::duration(CRUMB_FADE, cx));
    let hover = transition(
        (("top-strip-crumb", ix), "hover"),
        if *hovered.read(cx) { 1f32 } else { 0. },
        fade.clone(),
        window,
        cx,
    );
    let selected = transition(
        (("top-strip-crumb", ix), "selected"),
        if crumb.selected { 1f32 } else { 0. },
        fade,
        window,
        cx,
    );

    // Layout writes the crumb's bounds here; the click reads them to anchor
    // the popover.
    let bounds = Rc::new(Cell::new(Bounds::default()));
    let recorder = {
        let bounds = bounds.clone();
        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
            .absolute()
            .size_full()
    };
    let on_crumb = on_crumb.clone();

    div()
        .id(("top-strip-crumb", ix))
        .relative()
        .flex()
        .items_center()
        .flex_none()
        .h(CRUMB_HEIGHT)
        .px(CRUMB_PAD)
        .mx(-CRUMB_PAD)
        .rounded(CRUMB_RADIUS)
        .cursor_pointer()
        .bg(t.hover_bg.opacity(hover * (1. - selected)))
        .when(selected > 0., |this| {
            this.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(CRUMB_RADIUS)
                    .bg(t.accent_tint.opacity(selected)),
            )
        })
        .child(label.text_color(base_color.blend(t.accent.opacity(selected))))
        .child(recorder)
        .on_hover(move |is_hovered, _, cx| {
            let is_hovered = *is_hovered;
            hovered.update(cx, |state, cx| {
                if *state != is_hovered {
                    *state = is_hovered;
                    cx.notify();
                }
            });
        })
        // Keep the press from starting a window drag.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| on_crumb(ix, bounds.get(), window, cx))
        .into_any_element()
}

impl RenderOnce for TopStrip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let TopStripInfo {
            crumbs,
            notices,
            unread,
            on_bell,
            on_clear,
            on_crumb,
            right,
            layout_buttons,
            compact,
        } = self.info;
        let leading = self.leading;
        let notices = Rc::new(notices);
        let contextual = !right.is_empty();
        let last = crumbs.len().saturating_sub(1);

        // Two gaps and the trail put the first label 22px after the mark. The
        // trailing padding keeps the last pill, which grows `CRUMB_PAD` past
        // its label, inside the clip.
        let mut path = h_flex()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .gap(GAP)
            .pl(MARK_TRAIL + GAP)
            .pr(CRUMB_PAD);
        for (ix, crumb) in crumbs.into_iter().enumerate() {
            if ix > 0 {
                path = path.child(
                    Icon::new(IconName::ChevronRight)
                        .size(CHEVRON)
                        .flex_none()
                        .text_color(t.line_number),
                );
            }
            path = path.child(render_crumb(ix, crumb, ix == last, &on_crumb, &t, window, cx));
        }

        let captions = caption_buttons(window, cx, &t);
        let client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        // Set by a press on the strip; the next move drags the window.
        let strip = window_moves(
            h_flex().id("top-strip").flex_none().w_full().h(t.top_strip_height),
            "top-strip-drag",
            window,
            cx,
        );

        // Flush with the caption buttons' rhythm, else the mark's inset.
        // Beside extra controls the frames put 4px (not 6) before the
        // captions, and 4px before the bell.
        let trailing_pad = if captions.is_some() {
            GAP + if contextual { CONTEXT_LEAD } else { CAPTION_LEAD } + GAP
        } else {
            LEFT_PAD
        };
        let bar = h_flex()
            .id("top-strip-bar")
            .h_full()
            .min_w_0()
            .flex_1()
            .pl(leading_inset(window))
            .gap(GAP)
            .when(!cfg!(target_family = "wasm"), |this| {
                this.window_control_area(WindowControlArea::Drag)
            })
            .when(cfg!(target_os = "linux") && client_decorated, |this| {
                this.on_mouse_down(MouseButton::Right, |event, window, _| {
                    window.show_window_menu(event.position)
                })
            });
        // A press on a control is not the start of a window move.
        let controls = || h_flex().h_full().gap(GAP).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        let bar = match compact {
            // Both sides take equal room, so the search box sits mid-window.
            Some(mut compact) => {
                let search = search_box(&mut compact, &t);
                let menu_bar = compact.menu.is_some();
                bar.child(
                    h_flex()
                        .h_full()
                        .flex_1()
                        .flex_basis(px(0.))
                        .gap(GAP)
                        .child(mark(&t, menu_bar, window, cx))
                        .children(compact.menu.map(|menu| controls().flex_none().child(menu)))
                        .children(leading),
                )
                .child(
                    controls()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            action_button("go-back", IconName::ArrowLeft, "Back", GoBack, &t)
                                .disabled(!compact.back),
                        )
                        .child(
                            action_button("go-forward", IconName::ArrowRight, "Forward", GoForward, &t)
                                .disabled(!compact.forward),
                        )
                        .children(search),
                )
                .child(
                    // Never narrower than its controls: the box gives way.
                    controls()
                        .flex_1()
                        .flex_basis(px(0.))
                        .justify_end()
                        .pr(trailing_pad)
                        .children(right)
                        .when(compact.docks, |this| {
                            this.child(
                                h_flex()
                                    .flex_none()
                                    .gap(px(2.))
                                    .child(action_button(
                                        "dock-left",
                                        IconName::PanelLeft,
                                        "Left side",
                                        ToggleLeftDock,
                                        &t,
                                    ))
                                    .child(action_button(
                                        "dock-bottom",
                                        IconName::PanelBottom,
                                        "Bottom panel",
                                        ToggleTerminalDock,
                                        &t,
                                    ))
                                    .child(action_button(
                                        "dock-right",
                                        IconName::PanelRight,
                                        "Right side",
                                        ToggleRightDock,
                                        &t,
                                    )),
                            )
                        })
                        .child(action_button("settings", IconName::Settings, "Settings", OpenSettings, &t)),
                )
            }
            None => bar
                .child(
                    h_flex()
                        .h_full()
                        .min_w_0()
                        .flex_1()
                        .gap(GAP)
                        .child(mark(&t, false, window, cx))
                        .children(leading)
                        .child(path),
                )
                .child(
                    controls()
                        .flex_none()
                        .pr(trailing_pad)
                        .children(right)
                        .when(contextual, |this| this.child(div().flex_none().w(CONTEXT_LEAD)))
                        .when(layout_buttons, |this| {
                            this.child(layout_button(
                                "split-right",
                                IconName::Columns2,
                                concat!("Split right with a terminal (", crate::actions::secondary_name!(), "+\\)"),
                                SplitRight,
                                &t,
                            ))
                            .child(layout_button(
                                "split-down",
                                IconName::Rows2,
                                concat!("Split down with a terminal (", crate::actions::secondary_name!(), "+Shift+\\)"),
                                SplitDown,
                                &t,
                            ))
                        })
                        .child(bell(notices, unread, on_bell, on_clear, Anchor::TopRight, &t)),
                ),
        };

        strip
            .child(bar)
            .children(captions)
    }
}
