//! The dock chip menu: the glass menu that rises from a flight-bar chip with
//! the files open in that block, recent files, and block actions.
//!
//! The workspace builds one per opening with plain data and listens for
//! [`DockMenuEvent`]s; it drops the menu after any event. Esc and clicks
//! outside play the exit animation first, then emit
//! [`DockMenuEvent::Dismissed`].

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use dove_git::ChangeKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    chrome::{agent_stack::flock_tile, flight_bar::ChipIcon},
    motion,
    panes::{file_icon, git_color},
    theme::{Tokens, tokens},
};

/// A tab open in the chip's block.
#[derive(Clone, Debug)]
pub struct DockMenuItem {
    pub panel: EntityId,
    pub path: Option<PathBuf>,
    pub label: SharedString,
    pub dirty: bool,
    /// The block's selected tab.
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockMenuEvent {
    /// Select this tab in its block.
    ActivatePanel(EntityId),
    /// Open a recent file.
    OpenPath(PathBuf),
    /// Close this tab.
    ClosePanel(EntityId),
    /// Split the block holding this panel (the block's active tab).
    Split(EntityId),
    /// Zoom the block holding this panel.
    Focus(EntityId),
    /// Close the block holding this panel.
    CloseBlock(EntityId),
    /// Esc or a click outside, after the exit animation.
    Dismissed,
}

/// Recent rows shown at most.
const MAX_RECENT: usize = 5;
/// Gap between the menu's caret and the dock bar.
const BAR_GAP: f32 = 10.;
const CARET_WIDTH: f32 = 14.;
const CARET_HEIGHT: f32 = 7.;
/// Block action buttons.
const ACTION_WIDTH: Pixels = px(70.);
const ACTION_HEIGHT: Pixels = px(56.);
/// Keeps the menu off the window edges.
const EDGE_MARGIN: f32 = 8.;
/// The menu rises from this far below its resting place.
const RISE: f32 = 14.;
const FADE_IN: Duration = Duration::from_millis(140);
const EXIT: Duration = Duration::from_millis(120);
const ROW_IN: Duration = Duration::from_millis(160);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuAction {
    Split,
    Focus,
    Close,
}

impl MenuAction {
    const ALL: [MenuAction; 3] = [MenuAction::Split, MenuAction::Focus, MenuAction::Close];

    fn icon(self) -> IconName {
        match self {
            MenuAction::Split => IconName::Columns2,
            MenuAction::Focus => IconName::Maximize2,
            MenuAction::Close => IconName::X,
        }
    }

    fn label(self) -> &'static str {
        match self {
            MenuAction::Split => "Split",
            MenuAction::Focus => "Focus",
            MenuAction::Close => "Close",
        }
    }

    fn event(self, panel: EntityId) -> DockMenuEvent {
        match self {
            MenuAction::Split => DockMenuEvent::Split(panel),
            MenuAction::Focus => DockMenuEvent::Focus(panel),
            MenuAction::Close => DockMenuEvent::CloseBlock(panel),
        }
    }
}

/// What the pointer or keyboard is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Open(usize),
    CloseTab(usize),
    Recent(usize),
    Action(MenuAction),
}

struct RecentRow {
    path: PathBuf,
    name: SharedString,
    /// Up to two parent folders, relative to the workspace root.
    detail: SharedString,
    git: Option<ChangeKind>,
}

pub struct DockMenu {
    focus_handle: FocusHandle,
    title: SharedString,
    icon: ChipIcon,
    group: Vec<DockMenuItem>,
    /// "3 files", from the group.
    count_label: SharedString,
    recent_paths: Vec<PathBuf>,
    recent: Vec<RecentRow>,
    root: Option<PathBuf>,
    git: HashMap<PathBuf, ChangeKind>,
    /// The digit of the chip's Alt+N shortcut.
    shortcut: Option<SharedString>,
    anchor_x: Pixels,
    highlight: Option<Target>,
    closing: bool,
    restore_focus: Option<FocusHandle>,
    close_task: Option<Task<()>>,
}

impl EventEmitter<DockMenuEvent> for DockMenu {}

impl Focusable for DockMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DockMenu {
    /// A menu for the chip whose centre is at `anchor_x` (window
    /// coordinates). It takes focus and gives it back when dismissed.
    pub fn new(
        title: SharedString,
        icon: ChipIcon,
        group: Vec<DockMenuItem>,
        recent: Vec<PathBuf>,
        anchor_x: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let restore_focus = window.focused(cx);
        focus_handle.focus(window, cx);
        let mut menu = Self {
            focus_handle,
            title,
            icon,
            count_label: SharedString::default(),
            group: Vec::new(),
            recent_paths: recent,
            recent: Vec::new(),
            root: None,
            git: HashMap::new(),
            shortcut: None,
            anchor_x,
            highlight: None,
            closing: false,
            restore_focus,
            close_task: None,
        };
        menu.apply_group(group);
        menu
    }

    /// Replace the block's tabs (e.g. after one closes).
    pub fn set_group(&mut self, group: Vec<DockMenuItem>, cx: &mut Context<Self>) {
        self.apply_group(group);
        self.highlight = None;
        cx.notify();
    }

    /// Replace the recent files, most recent first. Files open in the block
    /// are left out.
    pub fn set_recent(&mut self, recent: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.recent_paths = recent;
        self.rebuild_recent();
        self.highlight = None;
        cx.notify();
    }

    /// Git status of files, by absolute path, for the recent rows' dots.
    pub fn set_git_status(
        &mut self,
        statuses: impl IntoIterator<Item = (PathBuf, ChangeKind)>,
        cx: &mut Context<Self>,
    ) {
        self.git = statuses.into_iter().collect();
        for row in &mut self.recent {
            row.git = self.git.get(&row.path).copied();
        }
        cx.notify();
    }

    /// The workspace root recent rows' folders are shown relative to.
    pub fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.root = root;
        self.rebuild_recent();
        cx.notify();
    }

    /// The chip's Alt+N digit, shown in the header.
    pub fn set_shortcut(&mut self, digit: Option<u8>, cx: &mut Context<Self>) {
        self.shortcut = digit.map(|digit| SharedString::from(digit.to_string()));
        cx.notify();
    }

    /// Move the caret to a chip that moved (e.g. the bar relaid out).
    pub fn set_anchor_x(&mut self, anchor_x: Pixels, cx: &mut Context<Self>) {
        if self.anchor_x != anchor_x {
            self.anchor_x = anchor_x;
            cx.notify();
        }
    }

    /// Play the exit animation, give focus back, then emit
    /// [`DockMenuEvent::Dismissed`].
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.highlight = None;
        if let Some(focus) = self.restore_focus.take() {
            focus.focus(window, cx);
        }
        let exit = motion::duration(EXIT, cx);
        if exit.is_zero() {
            cx.emit(DockMenuEvent::Dismissed);
            return;
        }
        self.close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(exit).await;
            let _ = this.update(cx, |_, cx| cx.emit(DockMenuEvent::Dismissed));
        }));
        cx.notify();
    }

    fn apply_group(&mut self, group: Vec<DockMenuItem>) {
        let count = group.len();
        let noun = match (group.iter().all(|item| item.path.is_some()), count == 1) {
            (true, true) => "file",
            (true, false) => "files",
            (false, true) => "tab",
            (false, false) => "tabs",
        };
        self.count_label = format!("{count} {noun}").into();
        self.group = group;
        self.rebuild_recent();
    }

    fn rebuild_recent(&mut self) {
        let group = &self.group;
        let root = self.root.as_deref();
        let git = &self.git;
        self.recent = self
            .recent_paths
            .iter()
            .filter(|path| !group.iter().any(|item| item.path.as_ref() == Some(*path)))
            .take(MAX_RECENT)
            .map(|path| RecentRow {
                name: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned().into())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned().into()),
                detail: folder_detail(path, root),
                git: git.get(path).copied(),
                path: path.clone(),
            })
            .collect();
    }

    /// The panel block actions apply to: the active tab, else the first.
    fn target(&self) -> Option<EntityId> {
        self.group
            .iter()
            .find(|item| item.active)
            .or_else(|| self.group.first())
            .map(|item| item.panel)
    }

    fn activate(&mut self, target: Target, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let event = match target {
            Target::Open(ix) => self.group.get(ix).map(|item| DockMenuEvent::ActivatePanel(item.panel)),
            Target::CloseTab(ix) => self.group.get(ix).map(|item| DockMenuEvent::ClosePanel(item.panel)),
            Target::Recent(ix) => self.recent.get(ix).map(|row| DockMenuEvent::OpenPath(row.path.clone())),
            Target::Action(action) => self.target().map(|panel| action.event(panel)),
        };
        if let Some(event) = event {
            // The workspace focuses whatever the event opens.
            self.restore_focus = None;
            cx.emit(event);
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let rows = self.group.len() + self.recent.len();
        let current = match self.highlight {
            Some(Target::Open(ix) | Target::CloseTab(ix)) => Some(ix),
            Some(Target::Recent(ix)) => Some(self.group.len() + ix),
            _ => None,
        };
        let row_target = |ix: usize, group: usize| {
            if ix < group {
                Target::Open(ix)
            } else {
                Target::Recent(ix - group)
            }
        };
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(window, cx),
            "down" if rows > 0 => {
                let next = current.map_or(0, |ix| (ix + 1).min(rows - 1));
                self.highlight = Some(row_target(next, self.group.len()));
                cx.notify();
            }
            "up" if rows > 0 => {
                let next = current.map_or(rows - 1, |ix| ix.saturating_sub(1));
                self.highlight = Some(row_target(next, self.group.len()));
                cx.notify();
            }
            "enter" => {
                if let Some(target) = self.highlight {
                    self.activate(target, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn hover_listener(
        target: Target,
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovering: &bool, _, cx| {
            if this.closing {
                return;
            }
            if *hovering {
                this.highlight = Some(target);
            } else if this.highlight == Some(target) {
                // Leaving a tab's close button lands back on its row.
                this.highlight = match target {
                    Target::CloseTab(ix) => Some(Target::Open(ix)),
                    _ => None,
                };
            } else {
                return;
            }
            cx.notify();
        })
    }

    fn click_listener(
        target: Target,
        cx: &mut Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.activate(target, cx);
        })
    }

    fn render_header(&self, t: &Tokens) -> Div {
        // File blocks show the generic code-file glyph; the tab rows below
        // carry the per-file icons. Agent blocks show the agent glyph, Flock's
        // its logo.
        let tile = h_flex().flex_none().size(px(22.)).justify_center().rounded(px(6.)).bg(t.accent_tint);
        let tile = match &self.icon {
            ChipIcon::File(_) => tile.child(Icon::new(IconName::FileCodeCorner).text_color(t.accent).size(px(14.))),
            ChipIcon::Lucide(name) => tile.child(Icon::new(*name).text_color(t.accent).size(px(14.))),
            ChipIcon::Flock => flock_tile(px(22.), px(6.), t),
        };
        h_flex()
            .h(px(36.))
            .px(px(8.))
            .gap(px(8.))
            .child(tile)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(t.ui_size)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(self.count_label.clone()),
            )
            .child(div().flex_1())
            .when_some(self.shortcut.clone(), |header, digit| {
                header.child(kbd(t).child("Alt")).child(kbd(t).child(digit))
            })
    }

    fn render_open_row(&self, ix: usize, item: &DockMenuItem, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let target = Target::Open(ix);
        let close = Target::CloseTab(ix);
        let highlighted = matches!(self.highlight, Some(Target::Open(i) | Target::CloseTab(i)) if i == ix);
        let icon = match &item.path {
            Some(path) => file_icon(path, t.text_secondary, t).size(px(15.)).into_any_element(),
            None => match &self.icon {
                ChipIcon::Lucide(name) => Icon::new(*name).text_color(t.text_secondary).size(px(15.)).into_any_element(),
                ChipIcon::File(_) => Icon::new(IconName::File).text_color(t.text_secondary).size(px(15.)).into_any_element(),
                ChipIcon::Flock => flock_tile(px(15.), px(4.), t).into_any_element(),
            },
        };
        let (rest, hover) = if item.active {
            (t.accent_tint, t.accent_tint)
        } else {
            (t.hover_bg.opacity(0.), t.hover_bg)
        };

        let close_button = eased_bg(
            h_flex()
                .id(("dock-menu-close", ix))
                .flex_none()
                .size(px(22.))
                .justify_center()
                .rounded(px(7.))
                .child(Icon::new(IconName::X).size(px(13.)).text_color(t.text_muted))
                .on_hover(Self::hover_listener(close, cx))
                .on_click(Self::click_listener(close, cx)),
            ("dock-menu-close-hover", ix),
            self.highlight == Some(close),
            t.border_strong.opacity(0.),
            t.border_strong,
        );

        let row = h_flex()
            .id(("dock-menu-open", ix))
            .h(px(30.))
            .pl(px(10.))
            .pr(px(6.))
            .gap(px(8.))
            .rounded(px(8.))
            .cursor_pointer()
            .child(icon)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(t.ui_size)
                    .text_color(t.text)
                    .when(item.active, |label| label.font_weight(FontWeight::MEDIUM))
                    .child(item.label.clone()),
            )
            .when(item.dirty, |row| {
                row.child(div().flex_none().size(px(6.)).rounded_full().bg(t.accent))
            })
            .child(div().flex_1())
            .child(close_button)
            .on_hover(Self::hover_listener(target, cx))
            .on_click(Self::click_listener(target, cx));
        eased_bg(row, ("dock-menu-open-hover", ix), highlighted, rest, hover).into_any_element()
    }

    fn render_recent_row(&self, ix: usize, row: &RecentRow, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let target = Target::Recent(ix);
        let status = row.git.map(|kind| git_color(kind, t));
        let line = h_flex()
            .id(("dock-menu-recent", ix))
            .h(px(28.))
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(8.))
            .cursor_pointer()
            .child(div().flex_none().w(px(12.)))
            .child(file_icon(&row.path, t.text_secondary, t).size(px(15.)))
            .child(
                div()
                    .flex_none()
                    .max_w(px(170.))
                    .truncate()
                    .text_size(t.ui_size)
                    .text_color(status.unwrap_or(t.text))
                    .child(row.name.clone()),
            )
            .when(!row.detail.is_empty(), |line| {
                line.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(t.status_size)
                        .text_color(t.text_muted)
                        .child(row.detail.clone()),
                )
            })
            .child(div().flex_1())
            .when_some(status, |line, color| {
                line.child(div().flex_none().size(px(6.)).rounded_full().bg(color))
            })
            .on_hover(Self::hover_listener(target, cx))
            .on_click(Self::click_listener(target, cx));
        eased_bg(
            line,
            ("dock-menu-recent-hover", ix),
            self.highlight == Some(target),
            t.hover_bg.opacity(0.),
            t.hover_bg,
        )
        .into_any_element()
    }

    fn render_actions(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        h_flex()
            .h(ACTION_HEIGHT)
            .px(px(4.))
            .justify_between()
            .children(MenuAction::ALL.iter().map(|&action| {
                let target = Target::Action(action);
                let button = v_flex()
                    .id(action.label())
                    .flex_none()
                    .w(ACTION_WIDTH)
                    .h(ACTION_HEIGHT)
                    .gap(px(5.))
                    .items_center()
                    .justify_center()
                    .rounded(px(9.))
                    .cursor_pointer()
                    .child(Icon::new(action.icon()).size(px(17.)).text_color(t.text_secondary))
                    .child(
                        div()
                            .text_size(t.chip_size)
                            .text_color(t.text_secondary)
                            .child(action.label()),
                    )
                    .on_hover(Self::hover_listener(target, cx))
                    .on_click(Self::click_listener(target, cx));
                eased_bg(
                    button,
                    ("dock-menu-action-hover", action as usize),
                    self.highlight == Some(target),
                    t.hover_bg.opacity(0.),
                    t.hover_bg,
                )
            }))
    }
}

impl Render for DockMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let viewport = window.viewport_size();
        let width = t.popover_width.as_f32();
        let anchor = self.anchor_x.as_f32();
        let left = (anchor - width / 2.)
            .min(viewport.width.as_f32() - width - EDGE_MARGIN)
            .max(EDGE_MARGIN);
        let caret_x = (anchor - left - CARET_WIDTH / 2.).clamp(16., width - 16. - CARET_WIDTH);
        let bottom = (t.dock_bar_bottom + t.dock_bar_height).as_f32() + BAR_GAP;

        // Each line of the menu enters in turn.
        let mut lines: Vec<AnyElement> = Vec::with_capacity(self.group.len() + self.recent.len() + 6);
        lines.push(self.render_header(&t).into_any_element());
        if !self.group.is_empty() {
            lines.push(section_label("Open in this block", &t).into_any_element());
            for (ix, item) in self.group.iter().enumerate() {
                lines.push(self.render_open_row(ix, item, &t, cx));
            }
        }
        if !self.recent.is_empty() {
            lines.push(section_label("Recent", &t).into_any_element());
            for (ix, row) in self.recent.iter().enumerate() {
                lines.push(self.render_recent_row(ix, row, &t, cx));
            }
        }
        if self.target().is_some() {
            lines.push(
                div()
                    .p(px(4.))
                    .child(div().h(px(1.)).bg(t.border))
                    .into_any_element(),
            );
            lines.push(self.render_actions(&t, cx).into_any_element());
        }
        let lines = lines.into_iter().enumerate().map(|(ix, line)| {
            let delay = motion::stagger(ix, cx);
            let total = delay + motion::duration(ROW_IN, cx);
            v_flex()
                .relative()
                .child(line)
                .with_animation(("dock-menu-line", ix), Animation::new(total), move |line, t| {
                    let progress = ease_out_cubic(motion::delayed(t, delay, total));
                    line.opacity(progress).top(px(4. * (1. - progress)))
                })
        });

        let caret = {
            let fill = t.popover_bg;
            let stroke = t.glass_border;
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let top_left = bounds.origin;
                    let top_right = point(bounds.origin.x + bounds.size.width, bounds.origin.y);
                    let tip = point(
                        bounds.origin.x + bounds.size.width / 2.,
                        bounds.origin.y + bounds.size.height,
                    );
                    let mut shape = PathBuilder::fill();
                    shape.move_to(top_left);
                    shape.line_to(tip);
                    shape.line_to(top_right);
                    shape.close();
                    if let Ok(path) = shape.build() {
                        window.paint_path(path, fill);
                    }
                    let mut edge = PathBuilder::stroke(px(1.));
                    edge.move_to(top_left);
                    edge.line_to(tip);
                    edge.line_to(top_right);
                    if let Ok(path) = edge.build() {
                        window.paint_path(path, stroke);
                    }
                },
            )
            .absolute()
            .left(px(caret_x))
            // Overlap the menu's hairline so the caret reads as part of it.
            .bottom(px(-CARET_HEIGHT + 1.))
            .w(px(CARET_WIDTH))
            .h(px(CARET_HEIGHT))
        };

        let menu = v_flex()
            .id("dock-menu")
            .absolute()
            .left(px(left))
            .w(t.popover_width)
            .p(px(6.))
            .gap(px(1.))
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(lines)
            .child(caret);

        let menu = if self.closing {
            let exit = motion::duration(EXIT, cx);
            menu.with_animation("dock-menu-out", Animation::new(exit), move |menu, t| {
                let progress = ease_out_cubic(t);
                menu.opacity(1. - progress).bottom(px(bottom - 8. * progress))
            })
            .into_any_element()
        } else {
            let fade = motion::duration(FADE_IN, cx);
            menu.with_animation("dock-menu-in", Animation::new(fade), |menu, t| {
                menu.opacity(ease_out_cubic(t))
            })
            .with_spring(
                "dock-menu-rise",
                SpringAnimation::new(motion::spring_pop())
                    .to(px(bottom))
                    .from(px(bottom - RISE)),
                |menu, y| menu.map_element(|menu| menu.bottom(y)),
            )
            .into_any_element()
        };

        let root = div()
            .id("dove-dock-menu")
            .absolute()
            .inset_0()
            .key_context("DoveDockMenu")
            .track_focus(&self.focus_handle)
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_key_down(cx.listener(Self::on_key))
            .child(menu);
        if self.closing {
            root
        } else {
            let dismiss = |this: &mut Self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>| {
                this.dismiss(window, cx)
            };
            root.occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(dismiss))
                .on_mouse_down(MouseButton::Right, cx.listener(dismiss))
        }
    }
}

/// Spring `element`'s background between `rest` and `hover` as `on` flips.
fn eased_bg<E: Styled + IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
    on: bool,
    rest: Hsla,
    hover: Hsla,
) -> SpringAnimationElement<E> {
    element.with_spring(
        id,
        SpringAnimation::new(motion::spring_move()).to(on),
        move |element, phase| element.bg(phase.interpolate_clamped(rest, hover)),
    )
}

fn section_label(text: &'static str, t: &Tokens) -> Div {
    div()
        .h(px(26.))
        .pt(px(8.))
        .px(px(10.))
        .text_size(t.status_size)
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text_muted)
        .child(text)
}

/// A key chip.
fn kbd(t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .text_color(t.text_secondary)
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1. - t.clamp(0., 1.);
    1. - inv * inv * inv
}

/// The last two folders above `path`, relative to `root` when it is inside
/// it: `crates/dove/src/palette.rs` → `dove/src`.
fn folder_detail(path: &Path, root: Option<&Path>) -> SharedString {
    let Some(parent) = path.parent() else {
        return SharedString::default();
    };
    let relative = root
        .and_then(|root| parent.strip_prefix(root).ok())
        .unwrap_or(parent);
    let folders: Vec<&str> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    folders[folders.len().saturating_sub(2)..].join("/").into()
}
