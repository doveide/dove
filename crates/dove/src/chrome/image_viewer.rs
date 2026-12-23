//! The image viewer: a picture from the chat (a screenshot an agent took,
//! an image it showed) over the window, as large as the window takes.
//! It opens fitted (never past its actual size); the wheel, `+` and `-`
//! zoom it, `0` fits it and `1` shows it at its actual size; dragging pans
//! it when it is larger than the window. Above it: its caption, which of
//! the conversation's images it is with ‹ and › (or ← and →), and Copy
//! image, Open, Show in folder and Save as…. Esc, a click outside it or ✕
//! close it and give the focus back where it was; Tab stays inside.
//!
//! The picture is drawn by the image file pane's [`ImageView`] (its
//! reading, zoom, pan and size bar). Every window gets one [`ImageViewer`]
//! (a `Root` plugin, see [`init`]); it draws nothing while closed.

use std::{path::PathBuf, time::Duration};

use dove_agents::Item;
use gpui_kit::assets::IconName;
use gpui_kit::base::{Root, RootPlugin};
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{FitImage, ImageActualSize, ZoomImageIn, ZoomImageOut, secondary},
    kit::{IconBtn, popover, vertical_divider},
    motion,
    panes::image_view::{ImageView, Kind},
    project::NoticeLevel,
    theme::tokens,
    workspace::notify,
};

actions!(
    dove_image_viewer,
    [
        /// Close the image viewer.
        CloseImage,
        /// Show the conversation's image before this one.
        PreviousImage,
        /// Show the conversation's image after this one.
        NextImage,
        /// Move the focus to the viewer's next control.
        NextControl,
        /// Move the focus to the viewer's previous control.
        PreviousControl,
    ]
);

/// The viewer's key context.
const CONTEXT: &str = "DoveImageViewer";
/// Above every popover and the hover card (100), under a confirmation
/// (1000).
const PRIORITY: usize = 900;
/// Space kept between the viewer and the window's edges.
const EDGE: f32 = 28.;
const HEADER_HEIGHT: f32 = 44.;
const FADE_IN: Duration = Duration::from_millis(140);
/// How long Copy image shows its check.
const COPIED_FOR: Duration = Duration::from_millis(1500);

/// Bind the viewer's keys and give every window opened from now on its
/// viewer. Call once at startup, before the first window.
pub fn init(cx: &mut App) {
    let context = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", CloseImage, context),
        KeyBinding::new("left", PreviousImage, context),
        KeyBinding::new("right", NextImage, context),
        KeyBinding::new("tab", NextControl, context),
        KeyBinding::new("shift-tab", PreviousControl, context),
        KeyBinding::new("=", ZoomImageIn, context),
        KeyBinding::new("+", ZoomImageIn, context),
        KeyBinding::new("shift-=", ZoomImageIn, context),
        KeyBinding::new("-", ZoomImageOut, context),
        KeyBinding::new("0", FitImage, context),
        KeyBinding::new("1", ImageActualSize, context),
        // As in an image file's pane, also while a button has the focus.
        KeyBinding::new(secondary!("="), ZoomImageIn, context),
        KeyBinding::new(secondary!("+"), ZoomImageIn, context),
        KeyBinding::new(secondary!("-"), ZoomImageOut, context),
        KeyBinding::new(secondary!("0"), FitImage, context),
    ]);
    Root::register_plugin::<ImageViewer>(cx, ImageViewer::new);
}

/// An image the viewer shows: its file and the line under it in the chat.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewedImage {
    pub path: PathBuf,
    pub caption: Option<SharedString>,
}

impl ViewedImage {
    /// What the viewer's header says: the caption, or the file's name.
    fn title(&self) -> SharedString {
        self.caption.clone().unwrap_or_else(|| {
            self.path.file_name().map_or_else(|| self.path.to_string_lossy(), |name| name.to_string_lossy()).into_owned().into()
        })
    }
}

/// The images among a chat's `items`, and which of them item `item` is.
pub fn chat_images(items: &[Item], item: usize) -> (Vec<ViewedImage>, usize) {
    let mut images = Vec::new();
    let mut index = 0;
    for (ix, entry) in items.iter().enumerate() {
        if let Item::Image { path, caption, .. } = entry {
            if ix == item {
                index = images.len();
            }
            images.push(ViewedImage { path: path.clone(), caption: caption.clone().map(SharedString::from) });
        }
    }
    (images, index)
}

/// Show `images[index]` over `window`; ‹ and › step through `images`.
pub fn open(images: Vec<ViewedImage>, index: usize, window: &mut Window, cx: &mut App) {
    match window.root::<Root>().flatten().and_then(|root| root.read(cx).plugin::<ImageViewer>()) {
        Some(viewer) => viewer.update(cx, |viewer, cx| viewer.show(images, index, window, cx)),
        // Every dove window has a Root with the viewer (gpui_kit::open_window).
        None => log::error!("no image viewer in this window"),
    }
}

/// The open viewer.
struct Shown {
    images: Vec<ViewedImage>,
    index: usize,
    view: Entity<ImageView>,
    /// What had focus before the viewer took it.
    restore: Option<FocusHandle>,
}

/// A window's image viewer. Draws nothing while closed.
pub struct ImageViewer {
    focus: FocusHandle,
    shown: Option<Shown>,
    /// Bumped on every open: the fade's id.
    generation: u64,
    /// Copy image copied it: its check shows.
    copied: bool,
    _copy: Option<Task<()>>,
}

impl RootPlugin for ImageViewer {}

impl ImageViewer {
    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self { focus: cx.focus_handle(), shown: None, generation: 0, copied: false, _copy: None }
    }

    fn view_of(image: &ViewedImage, cx: &mut Context<Self>) -> Entity<ImageView> {
        // Only a hint: the file's content says what it is.
        let kind = Kind::by_name(&image.path).unwrap_or(Kind::Png);
        let path = image.path.clone();
        cx.new(|cx| ImageView::viewer(path, kind, cx))
    }

    fn show(&mut self, images: Vec<ViewedImage>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(image) = images.get(index) else { return };
        let view = Self::view_of(image, cx);
        let restore = match self.shown.take() {
            Some(open) => open.restore,
            None => window.focused(cx).filter(|focused| *focused != self.focus),
        };
        view.read(cx).focus_handle(cx).focus(window, cx);
        self.shown = Some(Shown { images, index, view, restore });
        self.generation += 1;
        self.copied = false;
        self._copy = None;
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inside = self.focus.contains_focused(window, cx) || window.focused(cx).is_none();
        let Some(shown) = self.shown.take() else { return };
        if inside && let Some(restore) = shown.restore {
            restore.focus(window, cx);
        }
        self.copied = false;
        self._copy = None;
        cx.notify();
    }

    /// The conversation's next image (`forward`) or previous one, round.
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.shown.as_ref().filter(|shown| shown.images.len() > 1) else { return };
        let count = shown.images.len();
        let index = if forward { (shown.index + 1) % count } else { (shown.index + count - 1) % count };
        let view = Self::view_of(&shown.images[index], cx);
        // The picture had the focus: the next one takes it.
        if shown.view.read(cx).focus_handle(cx).is_focused(window) {
            view.read(cx).focus_handle(cx).focus(window, cx);
        }
        if let Some(shown) = self.shown.as_mut() {
            shown.index = index;
            shown.view = view;
        }
        self.copied = false;
        self._copy = None;
        cx.notify();
    }

    fn current(&self) -> Option<&ViewedImage> {
        self.shown.as_ref().map(|shown| &shown.images[shown.index])
    }

    fn update_view(&self, cx: &mut Context<Self>, update: impl FnOnce(&mut ImageView, &mut Context<ImageView>)) {
        if let Some(view) = self.shown.as_ref().map(|shown| shown.view.clone()) {
            view.update(cx, update);
        }
    }

    /// Tab and Shift+Tab, kept inside the viewer: past its last control
    /// to its first, and back.
    fn move_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if forward {
            window.focus_next(cx);
            if !self.focus.contains_focused(window, cx) {
                // From the viewer itself, the next stop is its first control.
                self.focus.focus(window, cx);
                window.focus_next(cx);
            }
            return;
        }
        window.focus_prev(cx);
        if self.focus.contains_focused(window, cx) {
            return;
        }
        // Its last control: from the first, on until the next is outside.
        self.focus.focus(window, cx);
        let mut last: Option<FocusHandle> = None;
        for _ in 0..64 {
            window.focus_next(cx);
            let Some(focused) = window.focused(cx) else { break };
            if !self.focus.contains_focused(window, cx) || last.as_ref() == Some(&focused) {
                break;
            }
            last = Some(focused);
        }
        match last {
            Some(last) => last.focus(window, cx),
            None => self.focus.focus(window, cx),
        }
    }

    /// The image file on the clipboard, as a picture.
    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current().map(|image| image.path.clone()) else { return };
        let read = cx.background_executor().spawn(async move {
            let bytes = std::fs::read(&path)?;
            Ok::<_, std::io::Error>((Kind::by_content(&bytes).or_else(|| Kind::by_name(&path)), bytes))
        });
        self._copy = Some(cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let copied = this
                .update_in(cx, |this, window, cx| {
                    let copied = match read {
                        Ok((Some(kind), bytes)) => {
                            cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(kind.format(), bytes)));
                            true
                        }
                        Ok((None, _)) => {
                            notify(window, cx, NoticeLevel::Error, "This file isn't a picture dove can copy.");
                            false
                        }
                        Err(error) => {
                            notify(window, cx, NoticeLevel::Error, format!("The image wasn't copied: {error}"));
                            false
                        }
                    };
                    this.copied = copied;
                    cx.notify();
                    copied
                })
                .unwrap_or(false);
            if !copied {
                return;
            }
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        }));
    }

    /// A copy of the image file wherever the user picks.
    fn save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.current().map(|image| image.path.clone()) else { return };
        let name = source.file_name().map_or_else(|| "image.png".to_string(), |name| name.to_string_lossy().into_owned());
        let home = dove_os::paths::home_dir().unwrap_or_default();
        let picked = cx.prompt_for_new_path(&home, Some(&name));
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(target))) = picked.await else { return };
            let copied = cx.background_executor().spawn(async move { std::fs::copy(&source, &target) }).await;
            if let Err(error) = copied {
                let _ = cx.update(|window, cx| notify(window, cx, NoticeLevel::Error, format!("The image wasn't saved: {error}")));
            }
        })
        .detach();
    }
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown) = self.shown.as_ref() else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let viewport = window.viewport_size();
        let image = &shown.images[shown.index];
        let count = shown.images.len();
        let path = image.path.clone();
        let reveal = image.path.clone();

        let header = h_flex()
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .pl(px(16.))
            .pr(px(9.))
            .gap(px(4.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(image.title()),
            )
            .when(count > 1, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(format!("{} of {count}", shown.index + 1))),
                )
                .child(
                    IconBtn::new("image-viewer-previous", IconName::ChevronLeft)
                        .tooltip("Previous image (←)")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.step(false, window, cx))),
                )
                .child(
                    IconBtn::new("image-viewer-next", IconName::ChevronRight)
                        .tooltip("Next image (→)")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.step(true, window, cx))),
                )
                .child(vertical_divider(16., &t).mx(px(4.)))
            })
            .child(
                IconBtn::new("image-viewer-copy", if self.copied { IconName::Check } else { IconName::Copy })
                    .when(self.copied, |button| button.color(t.green))
                    .tooltip(if self.copied { "Copied" } else { "Copy image" })
                    .name("Copy image")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.copy(window, cx))),
            )
            .child(
                IconBtn::new("image-viewer-open", IconName::ExternalLink)
                    .tooltip("Open in its app")
                    .on_click(move |_, _, cx| cx.open_with_system(&path)),
            )
            .child(
                IconBtn::new("image-viewer-reveal", IconName::FolderOpen)
                    .tooltip("Show in folder")
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
            )
            .child(
                IconBtn::new("image-viewer-save", IconName::Download)
                    .tooltip("Save as…")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save_as(window, cx))),
            )
            .child(vertical_divider(16., &t).mx(px(4.)))
            .child(
                IconBtn::new("image-viewer-close", IconName::X)
                    .tooltip("Close (Esc)")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close(window, cx))),
            );

        let card = popover(&t)
            .id("image-viewer-card")
            .occlude()
            .w((viewport.width - px(EDGE * 2.)).max(px(0.)))
            .h((viewport.height - px(EDGE * 2.)).max(px(0.)))
            .font_family(t.ui_font.clone())
            .cursor_default()
            .child(header)
            .child(div().flex_1().min_h_0().child(shown.view.clone()));

        let overlay = div()
            .id("image-viewer")
            .absolute()
            .inset_0()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .tab_group()
            .tab_stop(false)
            .role(accesskit::Role::Dialog)
            .aria_label(SharedString::from(format!("Image: {}", image.title())))
            .on_action(cx.listener(|this, _: &CloseImage, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &PreviousImage, window, cx| this.step(false, window, cx)))
            .on_action(cx.listener(|this, _: &NextImage, window, cx| this.step(true, window, cx)))
            .on_action(cx.listener(|this, _: &NextControl, window, cx| this.move_focus(true, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousControl, window, cx| this.move_focus(false, window, cx)))
            .on_action(cx.listener(|this, _: &ZoomImageIn, _, cx| this.update_view(cx, |view, cx| view.zoom_step(true, cx))))
            .on_action(cx.listener(|this, _: &ZoomImageOut, _, cx| this.update_view(cx, |view, cx| view.zoom_step(false, cx))))
            .on_action(cx.listener(|this, _: &FitImage, _, cx| this.update_view(cx, ImageView::fit)))
            .on_action(cx.listener(|this, _: &ImageActualSize, _, cx| this.update_view(cx, ImageView::actual_size)))
            .child(
                div()
                    .id("image-viewer-scrim")
                    .absolute()
                    .inset_0()
                    .bg(t.scrim)
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| this.close(window, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _: &MouseDownEvent, window, cx| this.close(window, cx))),
            )
            .child(div().absolute().inset_0().flex().items_center().justify_center().child(card));
        let fade_in = motion::duration(FADE_IN, cx);
        let overlay = if fade_in.is_zero() {
            overlay.into_any_element()
        } else {
            overlay
                .with_animation(
                    ("image-viewer-fade", self.generation),
                    Animation::new(fade_in).with_easing(ease_out_quint()),
                    |overlay, delta| overlay.opacity(delta),
                )
                .into_any_element()
        };
        deferred(overlay).with_priority(PRIORITY).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn an_image_is_found_among_the_chats_images() {
        let image = |id: &str, caption: Option<&str>| Item::Image {
            id: id.into(),
            path: PathBuf::from(format!("{id}.png")),
            caption: caption.map(str::to_string),
            width: 4,
            height: 3,
            source: dove_agents::ImageSource::Screenshot,
        };
        let items = vec![
            Item::Assistant { id: "a".into(), text: "Here.".into() },
            image("one", Some("Poly")),
            Item::Assistant { id: "b".into(), text: "And".into() },
            image("two", None),
        ];
        let (images, index) = chat_images(&items, 3);
        assert_eq!(index, 1);
        assert_eq!(images.iter().map(|image| image.title().to_string()).collect::<Vec<_>>(), ["Poly", "two.png"]);
    }
}
