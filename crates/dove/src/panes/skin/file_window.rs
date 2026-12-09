//! "Open in new window" on an editor tab ("Editor tabs · interactions", the
//! tab's right-click menu): the file in a window of its own. The window's
//! editor is a second view of the tab's file ([`FilePanel::new_view_of`]):
//! edits, saves and the unsaved dot stay in step with the tab, which stays
//! where it was.

use gpui_kit::component::{dock::ClosePanel, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::CloseWindow,
    chrome::top_strip::{caption_buttons, leading_inset},
    panes::{PaneDeps, file::FilePanel, file_icon},
    theme::{ThemeId, tokens},
    win_icon,
    workspace::window_options,
};

/// The window: a title bar naming the file, then its editor.
pub(crate) struct FileWindow {
    file: Entity<FilePanel>,
    project: SharedString,
    _subscription: Subscription,
}

impl Render for FileWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let path = self.file.read(cx).path().to_path_buf();
        let name: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        let dirty = self.file.read(cx).is_dirty();
        let bar = h_flex()
            .id("dove-file-window-bar")
            .flex_none()
            .h(px(44.))
            .pl(leading_inset(window))
            .gap(px(8.))
            .bg(t.chrome_bg)
            .when(!cfg!(target_family = "wasm"), |this| this.window_control_area(WindowControlArea::Drag))
            .child(file_icon(&path, t.text_secondary, &t).size(px(14.)))
            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
            .when(dirty, |this| this.child(div().size(px(6.)).rounded_full().bg(t.text_secondary)))
            .child(div().text_size(px(13.)).text_color(t.text_muted).child(self.project.clone()))
            .child(div().flex_1())
            .children(caption_buttons(window, cx, &t));
        let bar = crate::chrome::top_strip::window_moves(bar, "dove-file-window-move", window, cx);
        // Its one file is its one pane: closing either closes the window
        // (the tab it came from keeps the file and its unsaved edits).
        v_flex()
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_action(|_: &ClosePanel, window, _| window.remove_window())
            .size_full()
            .gap(px(1.))
            .bg(t.hairline)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .child(bar)
            .child(div().flex_1().min_h_0().bg(t.panel_bg).child(self.file.clone()))
    }
}

/// Open `source`'s file in a new window, the size of `size`.
pub(super) fn open(source: Entity<FilePanel>, size: Size<Pixels>, cx: &mut App) {
    let project = cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).name()).unwrap_or_default();
    let title = source
        .read(cx)
        .path()
        .file_name()
        .map(|name| format!("{} · {project}", name.to_string_lossy()))
        .unwrap_or_else(|| project.to_string());
    let light = tokens(cx).id == ThemeId::Light;
    let options = window_options(size, cx);
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(&title);
        win_icon::attach(window, light);
        let file = cx.new(|cx| FilePanel::new_view_of(&source, window, cx));
        let focus = file.focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        cx.new(|cx| FileWindow {
            _subscription: cx.observe(&file, |_, _, cx| cx.notify()),
            file,
            project,
        })
    });
    if let Err(err) = opened {
        log::error!("could not open a window: {err:#}");
    }
}
