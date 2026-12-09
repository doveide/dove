//! The parts of the surface that are ordinary elements: file headers, fold
//! rows, the bodies of files that are not rows of code, and the states of a
//! change that is not all there. Each is built only while it is on screen.

use std::{path::Path, sync::Arc, time::Duration};

use dove_diff::Generated;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    BodyKind, CODE_GAP, DiffSurface, EDGE, FoldStep, LANE, NUMBER, SurfaceEvent,
    model::{Body, FOLD_STEP, FOLD_STEP_LARGE, LINE_HEIGHT, step_down, step_up},
};
use crate::{
    changes::{ChangeFile, FileId, FileKind, FileSide, FileStatus, LoadState},
    motion::{self, Pace},
    panes::file_icon,
    theme::{Tokens, tokens},
};

/// A file with more lines than this says how many it has.
const MANY_LINES: usize = 2000;
/// The before and after tiles of a picture.
const TILE: (f32, f32) = (96., 72.);
/// The one tile of Swipe and Onion.
const STAGE: (f32, f32) = (240., 180.);
/// Rows narrower than this (a narrow pane's diff) give a file's header the
/// short form: no change squares, Viewed as its box alone.
const HEADER_FULL: f32 = 420.;
/// A header's folder shrinks this much faster than its file name: the
/// folder is cut first, the name only once the folder is gone.
const FOLDER_SHRINK: f32 = 100.;

/// How the two versions of a picture are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PictureMode {
    #[default]
    SideBySide,
    /// One over the other, cut where the pointer is.
    Swipe,
    /// The new one over the old one, as strong as the pointer is far right.
    Onion,
}

impl PictureMode {
    /// How tall the body of a picture is in this mode.
    pub fn height(self) -> f32 {
        match self {
            PictureMode::SideBySide => 132.,
            PictureMode::Swipe | PictureMode::Onion => STAGE.1 + 60.,
        }
    }
}

/// One version of a picture.
#[derive(Clone)]
pub(crate) struct Picture {
    image: Arc<Image>,
    /// In pixels, when the format says.
    size: Option<(u32, u32)>,
    bytes: u64,
}

/// Both versions; a side without the file is `None`.
pub(crate) type Pictures = Result<[Option<Picture>; 2], SharedString>;

/// The picture format a file name says it is.
fn picture_format(name: &str) -> Option<ImageFormat> {
    let extension = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => return None,
    })
}

/// A size in bytes for reading: "811.6 KB".
pub(crate) fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.;
    let mut unit = 0;
    while value >= 1024. && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A count with thousands separated: "2,825".
pub(crate) fn count_label(count: usize) -> String {
    let digits = count.to_string();
    let mut label = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            label.push(',');
        }
        label.push(digit);
    }
    label
}

/// "1 line", "2 lines".
fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{} {}", count_label(count), if count == 1 { one } else { many })
}

/// The letter and colour of a file's status tile.
pub(crate) fn status_mark(status: FileStatus, t: &Tokens) -> (&'static str, Hsla) {
    match status {
        FileStatus::Added => ("A", t.git_added),
        FileStatus::Modified => ("M", t.git_modified),
        FileStatus::Deleted => ("D", t.git_deleted),
        FileStatus::Renamed { .. } => ("R", t.link),
        FileStatus::TypeChanged => ("T", t.git_modified),
        FileStatus::Conflicted => ("!", t.git_conflict),
    }
}

/// A status tile: 16 square, the status colour at 16 %.
pub(crate) fn status_tile(status: FileStatus, t: &Tokens) -> Div {
    let (letter, color) = status_mark(status, t);
    div()
        .flex_none()
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(color.opacity(0.16))
        .font_family(t.mono_font.clone())
        .font_weight(FontWeight::BOLD)
        .text_size(px(10.))
        .text_color(color)
        .child(letter)
}

/// `+n −n` in the code font.
pub(crate) fn counts(added: usize, removed: usize, size: f32, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(6.))
        .font_family(t.mono_font.clone())
        .text_size(px(size))
        .when(added > 0 || removed == 0, |this| this.child(div().text_color(t.git_added).child(format!("+{}", count_label(added)))))
        .when(removed > 0, |this| this.child(div().text_color(t.git_deleted).child(format!("\u{2212}{}", count_label(removed)))))
}

/// A small note on a header: "92% similar", "Binary".
fn chip(label: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .bg(t.text.opacity(0.06))
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(11.))
        .text_color(t.text_muted)
        .child(label.into())
}

/// A 24 square button with one icon.
pub(crate) fn icon_button(id: impl Into<ElementId>, icon: IconName, tip: &'static str, t: &Tokens) -> Stateful<Div> {
    let (hover, pressed) = (t.text.opacity(0.07), t.text.opacity(0.11));
    div()
        .id(id)
        .flex_none()
        .size(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .active(move |style| style.bg(pressed))
        .child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
}

/// A quiet button with a label: "Show diff", "Show in Files".
fn text_button(id: impl Into<ElementId>, icon: Option<IconName>, label: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.text.opacity(0.11);
    h_flex()
        .id(id)
        .flex_none()
        .h(px(26.))
        .px(px(9.))
        .gap(px(6.))
        .rounded(px(7.))
        .bg(t.text.opacity(0.06))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .text_size(px(12.))
        .text_color(t.text)
        .children(icon.map(|icon| Icon::new(icon).size(px(13.)).text_color(t.text_secondary)))
        .child(label)
}

/// A key in the code font beside a label.
pub(super) fn key_hint(key: &'static str, t: &Tokens) -> Div {
    div().font_family(t.mono_font.clone()).text_size(px(10.)).text_color(t.text_muted).child(key)
}

/// Who writes a generated file, for the line that says why it is collapsed.
fn generated_reason(file: &ChangeFile, why: Generated) -> SharedString {
    let name = file.display.rsplit('/').next().unwrap_or(&file.display);
    let writer = match name {
        "Cargo.lock" => Some("Cargo"),
        "package-lock.json" | "npm-shrinkwrap.json" => Some("npm"),
        "yarn.lock" => Some("Yarn"),
        "pnpm-lock.yaml" => Some("pnpm"),
        "bun.lock" | "bun.lockb" => Some("Bun"),
        "go.sum" => Some("Go"),
        "poetry.lock" => Some("Poetry"),
        "uv.lock" => Some("uv"),
        "Gemfile.lock" => Some("Bundler"),
        "composer.lock" => Some("Composer"),
        "flake.lock" => Some("Nix"),
        _ => None,
    };
    match (why, writer) {
        (_, Some(writer)) => format!("Collapsed because {writer} writes this file. Its diff is one click away.").into(),
        (Generated::Lockfile, None) => "Collapsed because a package manager writes this file. Its diff is one click away.".into(),
        (Generated::Minified, None) => "Collapsed because this file is minified. Its diff is one click away.".into(),
        (Generated::Marker, None) => "Collapsed because this file says a tool generates it. Its diff is one click away.".into(),
        (Generated::Name, None) => "Collapsed because a tool generates this file. Its diff is one click away.".into(),
    }
}

impl DiffSurface {
    /// The header of file `place`; `pinned` when it is held at the top over
    /// its own file.
    pub(crate) fn header(&self, place: usize, pinned: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let state = &self.files[place];
        let (id, serial) = (state.id, state.serial);
        let Some(file) = self.change_set().read(cx).file(id).cloned() else {
            return div().into_any_element();
        };
        let closed = state.body == BodyKind::Closed;
        let viewed = state.viewed;
        // Before the rows were first drawn their width is not known.
        let short = self.width() > 0. && self.width() < HEADER_FULL;
        let path = Path::new(&*file.display);
        let (directory, name) = match file.display.rfind('/') {
            Some(slash) => (file.display[..slash + 1].to_string(), file.display[slash + 1..].to_string()),
            None => (String::new(), file.display.to_string()),
        };
        let lines = state.data.as_ref().map(|data| data.diff.new_lines().len().max(data.diff.old_lines().len()));
        let mut chips = Vec::new();
        if let FileStatus::Renamed { similarity } = file.status {
            chips.push(chip(format!("{similarity}% similar"), &t));
        }
        match file.kind {
            FileKind::Binary { .. } => chips.push(chip("Binary", &t)),
            FileKind::Image { .. } => chips.push(chip("Image", &t)),
            FileKind::Text => {}
        }
        if file.generated.is_some() {
            chips.push(chip("Generated", &t));
        }
        match file.status {
            FileStatus::Conflicted => chips.push(chip("Conflicted", &t).text_color(t.git_conflict)),
            FileStatus::TypeChanged => chips.push(chip("Kind changed", &t)),
            _ => {}
        }
        if let Some(lines) = lines.filter(|lines| *lines > MANY_LINES) {
            chips.push(chip(plural(lines, "line", "lines"), &t));
        }
        if state.data.as_ref().is_some_and(|data| data.summary.line_endings_changed.is_some()) {
            chips.push(chip("Line endings changed", &t));
        }
        // The file is the editor right now, or can become it.
        let edited = self.editing.as_ref().filter(|editing| editing.file == id).map(|editing| (editing.conflict, editing.unsaved()));
        let can_edit = edited.is_none() && self.can_edit(id, cx);
        if edited.is_some() {
            chips.push(chip("Editing", &t).bg(t.accent.opacity(0.14)).text_color(t.accent));
        }
        let saving = edited.map(|(conflict, unsaved)| {
            let (text, color) = match (conflict, unsaved) {
                (true, true) => {
                    (concat!("Changed on disk: not saved. ", crate::actions::secondary_name!(), "+S saves your text over it"), t.warning)
                }
                (true, false) => (
                    concat!(
                        "Changed on disk. Esc shows what it holds now; ",
                        crate::actions::secondary_name!(),
                        "+S saves the text here over it"
                    ),
                    t.warning,
                ),
                (false, _) => ("Saved to the file as you type", t.text_muted),
            };
            div().min_w_0().truncate().text_size(px(12.)).text_color(color).child(text)
        });
        let editing = file.editing.as_ref().map(|agent| {
            h_flex()
                .flex_none()
                .gap(px(6.))
                .child(div().size(px(6.)).rounded_full().bg(t.accent))
                .child(div().text_size(px(12.)).text_color(t.text_secondary).child(format!("{agent} is editing")))
        });
        let stat = file.counts.filter(|_| !short).map(|counts| {
            let total = counts.added + counts.removed;
            let added = if total == 0 { 0 } else { ((counts.added as f32 / total as f32) * 5.).round() as usize };
            // A file with both keeps a square of each.
            let added = if counts.removed > 0 { added.min(4) } else { added };
            let added = if counts.added > 0 { added.max(1) } else { added };
            h_flex().flex_none().gap(px(2.)).children((0..5).map(|square| {
                let color = match () {
                    _ if total == 0 => t.text.opacity(0.1),
                    _ if square < added => t.git_added,
                    _ => t.git_deleted,
                };
                div().size(px(6.)).rounded(px(1.5)).bg(color)
            }))
        });
        let shadow = pinned.then(|| BoxShadow {
            color: t.shadow.opacity(0.66),
            offset: point(px(0.), px(6.)),
            blur_radius: px(14.),
            spread_radius: px(0.),
            inset: false,
        });
        let name_weight = FontWeight::MEDIUM;
        let old_path = file.old_display.clone();
        let hover = t.text.opacity(0.07);
        let weak = cx.weak_entity();
        let badge = self.host.clone().and_then(|host| (host.header)(id, window, cx));
        h_flex()
            .id(("diff-header", serial * 2 + u64::from(pinned)))
            .size_full()
            .block_mouse_except_scroll()
            .pl(px(6.))
            .pr(px(8.))
            .gap(px(7.))
            .bg(t.raised_bg)
            .border_t_1()
            .border_b_1()
            .border_color(if edited.is_some() { t.accent_border } else { t.border })
            .when(edited.is_some(), |this| this.border_l_1().border_r_1())
            .when_some(shadow, |this, shadow| this.shadow(vec![shadow]))
            .text_size(px(12.5))
            .when(viewed, |this| this.text_color(t.text_muted))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.toggle_collapsed(id, cx);
                }
            }))
            .child(
                div()
                    .id(("diff-collapse", serial))
                    .flex_none()
                    .size(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(
                        Icon::new(if closed { IconName::ChevronRight } else { IconName::ChevronDown })
                            .size(px(12.))
                            .text_color(t.text_muted),
                    )
                    .tooltip(move |window, cx| Tooltip::new(if closed { "Show this file" } else { "Collapse this file" }).build(window, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.toggle_collapsed(id, cx);
                    })),
            )
            .child(status_tile(file.status, &t).when(viewed, |this| this.opacity(0.6)))
            .child(file_icon(path, t.text_muted, &t).size(px(14.)).flex_none())
            .when_some(old_path, |this, old| {
                this.child(div().min_w_0().truncate().text_color(t.text_muted).line_through().child(old))
                    .child(Icon::new(IconName::ArrowRight).size(px(12.)).text_color(t.text_muted).flex_none())
            })
            // The folder gives way first, then the name is cut short.
            .child(
                h_flex()
                    .min_w_0()
                    .child(div().min_w_0().flex_shrink(FOLDER_SHRINK).truncate().text_color(t.text_muted).child(directory))
                    .child(div().min_w_0().truncate().font_weight(name_weight).when(!viewed, |this| this.text_color(t.text)).child(name)),
            )
            .children(file.counts.map(|file_counts| counts(file_counts.added, file_counts.removed, 11.5, &t).ml(px(5.))))
            .children(stat)
            .children(chips)
            .children(editing)
            .children(saving)
            .children(badge)
            .child(div().flex_1())
            .map(|this| match edited {
                // Done stands where Viewed does while the file is edited.
                Some(_) => this.child(self.done_button(serial, &t, cx)),
                None => this.child(self.viewed_chip(id, serial, viewed, !short, &t, cx)),
            })
            .when(can_edit, |this| {
                this.child(icon_button(("diff-edit", serial), IconName::Pencil, "Edit this file here (E)", &t).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.edit_file(id, window, cx);
                    },
                )))
            })
            .child(icon_button(("diff-open", serial), IconName::SquareArrowOutUpRight, "Open in the editor", &t).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_in_editor(id, cx);
                },
            )))
            .child({
                use gpui_kit::component::{
                    Sizable as _,
                    button::{Button, ButtonVariants as _},
                    menu::{DropdownMenu as _, PopupMenuItem},
                };
                let display = file.display.clone();
                let absolute = file.new_path.clone().or_else(|| file.old_path.clone());
                let acts = self.change_set().read(cx).actions().acts();
                Button::new(("diff-more", serial))
                    .icon(IconName::Ellipsis)
                    .small()
                    .ghost()
                    .tab_stop(false)
                    .dropdown_menu(move |menu, _, _| {
                        let (display, absolute, weak) = (display.clone(), absolute.clone(), weak.clone());
                        let collapse_all = weak.clone();
                        let expand_all = weak.clone();
                        // What the source can do to this file, then to all
                        // of them.
                        let mut menu = menu.min_w(px(220.));
                        for &act in acts {
                            let (label, _, icon) = super::act::file_act_face(act);
                            let weak = weak.clone();
                            menu = menu.item(PopupMenuItem::new(label).icon(icon).on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| this.act_on_file(id, act, cx));
                            }));
                        }
                        menu = menu.separator();
                        for &act in acts {
                            let (_, label, icon) = super::act::file_act_face(act);
                            let weak = weak.clone();
                            menu = menu.item(PopupMenuItem::new(label).icon(icon).on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| this.act_on_everything(act, cx));
                            }));
                        }
                        menu.separator()
                            .item(PopupMenuItem::new("Copy path").icon(IconName::Copy).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(display.to_string()));
                            }))
                            .item(PopupMenuItem::new("Copy full path").icon(IconName::Copy).on_click(move |_, _, cx| {
                                if let Some(path) = &absolute {
                                    cx.write_to_clipboard(ClipboardItem::new_string(path.to_string_lossy().into_owned()));
                                }
                            }))
                            .separator()
                            .item(PopupMenuItem::new("Collapse every file").icon(IconName::ChevronsDownUp).on_click(move |_, _, cx| {
                                let _ = collapse_all.update(cx, |this, cx| this.collapse_all(true, cx));
                            }))
                            .item(PopupMenuItem::new("Show every file").icon(IconName::ChevronsUpDown).on_click(move |_, _, cx| {
                                let _ = expand_all.update(cx, |this, cx| this.collapse_all(false, cx));
                            }))
                    })
                    .anchor(Anchor::TopRight)
            })
            .into_any_element()
    }

    /// Done on the header of the file being edited: 24 high, filled.
    fn done_button(&self, serial: u64, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let hover = t.primary.opacity(0.85);
        h_flex()
            .id(("diff-done", serial))
            .flex_none()
            .h(px(24.))
            .px(px(10.))
            .gap(px(7.))
            .rounded(px(6.))
            .cursor_pointer()
            .bg(t.primary)
            .hover(move |style| style.bg(hover))
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(12.))
            .text_color(t.on_primary)
            .child("Done")
            .child(div().font_family(t.mono_font.clone()).text_size(px(10.)).text_color(t.on_primary.opacity(0.7)).child("Esc"))
            .tooltip(move |window, cx| Tooltip::new("Save and show the diff again").build(window, cx))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.finish_editing(cx);
            }))
    }

    /// The Viewed check on a header, with its label where there is room.
    fn viewed_chip(&self, id: FileId, serial: u64, viewed: bool, label: bool, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let hover = t.text.opacity(0.06);
        h_flex()
            .id(("diff-viewed", serial))
            .flex_none()
            .h(px(24.))
            .px(px(7.))
            .gap(px(7.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(viewed, |this| this.bg(t.accent.opacity(0.12)))
            .when(!viewed, |this| this.hover(move |style| style.bg(hover)))
            .child(
                div()
                    .size(px(14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .when(viewed, |this| this.bg(t.accent).child(Icon::new(IconName::Check).size(px(11.)).text_color(t.on_primary)))
                    .when(!viewed, |this| this.border_1().border_color(t.text_muted.opacity(0.7))),
            )
            .when(label, |this| {
                this.child(div().text_size(px(12.)).text_color(if viewed { t.text } else { t.text_secondary }).child("Viewed"))
            })
            .tooltip(move |window, cx| {
                Tooltip::new(if viewed { "Look at this file again" } else { "Mark as viewed and go to the next file" }).build(window, cx)
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.set_viewed(id, !viewed, cx);
            }))
    }

    /// Collapse the body of every file, or show them all.
    pub(crate) fn collapse_all(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        // Files are collapsed as diffs: the editor on one closes first.
        if collapsed && !self.finish_editing(cx) {
            return;
        }
        self.anchored(|this| {
            for place in 0..this.files.len() {
                this.files[place].collapsed = collapsed;
                if !collapsed {
                    this.files[place].viewed = false;
                }
                this.lay_out(place, cx);
            }
        });
        self.pump(cx);
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// The fold row of `region` in file `place`: how many lines it holds,
    /// the block they are in, and the controls that open them. `selected`:
    /// the lines it holds are part of the selection.
    pub(crate) fn fold_row(&self, place: usize, region: usize, selected: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let state = &self.files[place];
        let (id, serial) = (state.id, state.serial);
        let Some(data) = &state.data else {
            return div().into_any_element();
        };
        let fold = &data.regions[region];
        let hidden = state.open.get(region).copied().unwrap_or_default().hidden(fold.len());
        let lines = fold.new.start + hidden.start..fold.new.start + hidden.end;
        // Down continues from a change above, Up from a change below: a run
        // at the top of the file has nothing above it, one at the end
        // nothing below.
        let has_down = fold.rows.start > 0;
        let has_up = fold.rows.end < data.diff.row_count();
        let down = step_down(&data.new, data.diff.new_lines(), lines.clone(), FOLD_STEP);
        let up = step_up(&data.new, data.diff.new_lines(), lines.clone(), FOLD_STEP);
        let note = self.host.as_ref().and_then(|host| (host.fold)(id, lines.clone(), window, cx));
        let group = SharedString::from(format!("diff-fold-{serial}-{region}"));
        let key = serial * 4096 + region as u64;
        let button =
            |name: &'static str, icon: IconName, tip: &'static str, how: fn(bool) -> FoldStep, t: &Tokens, cx: &mut Context<Self>| {
                let (hover, pressed, ink) = (t.text.opacity(0.07), t.text.opacity(0.10), t.text_secondary);
                div()
                    .id((name, key))
                    .flex_none()
                    .size(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(t.text_muted)
                    .hover(move |style| style.bg(hover).text_color(ink))
                    .active(move |style| style.bg(pressed))
                    .child(Icon::new(icon).size(px(13.)))
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_fold(id, region, how(event.modifiers().shift), cx);
                    }))
            };
        let mut hints = Vec::new();
        if has_up {
            hints.push(format!("Up {up}"));
        }
        if has_down {
            hints.push(format!("Down {down}"));
        }
        hints.push(format!("All {}", count_label(hidden.len())));
        let label = match &note {
            Some((note, _)) => format!("{} \u{b7} {note}", plural(hidden.len(), "unmodified line", "unmodified lines")),
            None => plural(hidden.len(), "unmodified line", "unmodified lines"),
        };
        let hover = t.text.opacity(0.055);
        h_flex()
            .id(("diff-fold", key))
            .group(group.clone())
            .size_full()
            .block_mouse_except_scroll()
            .when(selected, |this| this.bg(t.accent_tint))
            .when(!selected, |this| this.bg(t.text.opacity(0.028)).hover(move |style| style.bg(hover)))
            .child(div().flex_none().w(px(LANE)).h_full().flex().items_center().justify_center().children(note.map(|(_, mark)| mark)))
            .child(
                h_flex()
                    .flex_none()
                    .w(px(2. * NUMBER))
                    .justify_center()
                    .gap(px(4.))
                    .when(has_up, |this| {
                        this.child(button(
                            "diff-fold-up",
                            IconName::ChevronUp,
                            "Show the lines above the next change (Shift: 50)",
                            |shift| FoldStep::Up(if shift { FOLD_STEP_LARGE } else { FOLD_STEP }),
                            &t,
                            cx,
                        ))
                    })
                    .when(has_down, |this| {
                        this.child(button(
                            "diff-fold-down",
                            IconName::ChevronDown,
                            "Show the lines after the change above (Shift: 50)",
                            |shift| FoldStep::Down(if shift { FOLD_STEP_LARGE } else { FOLD_STEP }),
                            &t,
                            cx,
                        ))
                    })
                    .child(button("diff-fold-all", IconName::UnfoldVertical, "Show all of these lines", |_| FoldStep::All, &t, cx)),
            )
            .child(div().flex_none().w(px(EDGE + CODE_GAP)))
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(label))
            .children(fold.label.clone().map(|block| {
                div()
                    .ml(px(10.))
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.line_number)
                    .child(block)
            }))
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .mr(px(12.))
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .invisible()
                    .group_hover(group, |style| style.visible())
                    .child(hints.join(" \u{b7} ")),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                // A double click anywhere on the row opens it all.
                if event.click_count() == 2 {
                    this.open_fold(id, region, FoldStep::All, cx);
                }
            }))
            .into_any_element()
    }

    /// The block under the header of a file that is not rows of code.
    pub(crate) fn body(&mut self, place: usize, body: Body, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        match body {
            Body::Skeleton => skeleton(&t, cx),
            Body::Image => {
                self.load_pictures(place, cx);
                self.picture_body(place, &t, cx)
            }
            Body::Note => self.note(place, &t, cx),
            Body::Editor => self.editor_body(place, window, cx),
        }
    }

    /// One line about a file, with the one thing to do about it.
    fn note(&self, place: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.files[place];
        let (id, serial) = (state.id, state.serial);
        let Some(file) = self.change_set().read(cx).file(id).cloned() else {
            return div().into_any_element();
        };
        let row = h_flex().size_full().block_mouse_except_scroll().pl(px(self.text_inset())).pr(px(12.)).gap(px(10.)).text_size(px(12.5));
        let secondary = |text: SharedString| div().min_w_0().truncate().text_color(t.text_secondary).child(text);
        match state.body {
            BodyKind::Binary => {
                let FileKind::Binary { old_size, new_size } = file.kind else {
                    return row.into_any_element();
                };
                let sizes = match (old_size, new_size) {
                    (Some(old), Some(new)) => format!("{} \u{2192} {}", size_label(old), size_label(new)),
                    (None, Some(new)) => size_label(new),
                    (Some(old), None) => size_label(old),
                    (None, None) => String::new(),
                };
                let what = match file.status {
                    FileStatus::Added => "Binary file added",
                    FileStatus::Deleted => "Binary file deleted",
                    _ => "Binary file changed",
                };
                let path = file.new_path.clone().or_else(|| file.old_path.clone());
                row.child(div().flex_none().text_color(t.text_secondary).child(what))
                    .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(sizes))
                    .child(div().flex_1())
                    .children(path.map(|path| {
                        text_button(("diff-reveal", serial), Some(IconName::FolderOpen), "Show in Files", t)
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(SurfaceEvent::Reveal(path.clone()))))
                    }))
                    .into_any_element()
            }
            BodyKind::Generated => {
                let reason = file.generated.map(|why| generated_reason(&file, why)).unwrap_or_default();
                row.pl(px(LANE + 10.))
                    .child(Icon::new(IconName::Package).size(px(14.)).text_color(t.text_muted).flex_none())
                    .child(secondary(reason))
                    .child(div().flex_1())
                    .child(
                        text_button(("diff-show-generated", serial), None, "Show diff", t)
                            .child(key_hint("X", t))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show_generated(id, cx))),
                    )
                    .into_any_element()
            }
            BodyKind::Failed => {
                let message = state.failed.clone().unwrap_or_default();
                row.child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(t.warning).flex_none())
                    .child(secondary(format!("This file could not be read: {message}").into()))
                    .child(div().flex_1())
                    .child(
                        text_button(("diff-retry", serial), Some(IconName::RotateCw), "Try again", t)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.retry(id, cx))),
                    )
                    .into_any_element()
            }
            BodyKind::Opaque => row.child(secondary(state.opaque.clone().unwrap_or_default())).into_any_element(),
            _ => {
                let what = match file.status {
                    FileStatus::Added => "An empty file was added.",
                    FileStatus::Deleted => "An empty file was deleted.",
                    FileStatus::Renamed { .. } => "The file moved. Its text is the same.",
                    _ => "Nothing to show: both versions are empty.",
                };
                row.child(secondary(what.into())).into_any_element()
            }
        }
    }

    /// Read both versions of a picture, once per file revision.
    fn load_pictures(&mut self, place: usize, cx: &mut Context<Self>) {
        let state = &mut self.files[place];
        let id = state.id;
        let Some(file) = self.set.read(cx).file(id) else {
            return;
        };
        let revision = file.revision;
        if state.picturing || state.pictures.as_ref().is_some_and(|(read, _)| *read == revision) {
            return;
        }
        state.picturing = true;
        let formats = [file.old_display.as_deref().unwrap_or(&file.display), &*file.display].map(picture_format);
        let reads = [FileSide::Old, FileSide::New].map(|side| self.set.read(cx).load_bytes(id, side, cx));
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let [old, new] = reads;
            let (old, new) = (old.await, new.await);
            let pictures: Pictures = background
                .spawn(async move {
                    let picture = |bytes: Option<Arc<[u8]>>, format: Option<ImageFormat>| {
                        let (bytes, format) = (bytes?, format?);
                        let size = image::ImageReader::new(std::io::Cursor::new(&bytes[..]))
                            .with_guessed_format()
                            .ok()
                            .and_then(|reader| reader.into_dimensions().ok());
                        Some(Picture { image: Arc::new(Image::from_bytes(format, bytes.to_vec())), size, bytes: bytes.len() as u64 })
                    };
                    Ok([picture(old?, formats[0]), picture(new?, formats[1])])
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(place) = this.place(id) {
                    this.files[place].picturing = false;
                    this.files[place].pictures = Some((revision, pictures));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Before and after of a picture, side by side, swiped or blended.
    fn picture_body(&self, place: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.files[place];
        let (id, serial, mode, at) = (state.id, state.serial, state.picture_mode, state.picture_at);
        let row =
            h_flex().size_full().block_mouse_except_scroll().pl(px(self.text_inset())).pr(px(12.)).gap(px(16.)).items_start().pt(px(12.));
        let pictures = match &state.pictures {
            Some((_, Ok(pictures))) => pictures,
            Some((_, Err(message))) => {
                return row
                    .child(
                        div().text_size(px(12.5)).text_color(t.text_secondary).child(format!("This picture could not be read: {message}")),
                    )
                    .into_any_element();
            }
            None => return row.child(div().w(px(TILE.0)).h(px(TILE.1)).rounded(px(8.)).bg(t.text.opacity(0.06))).into_any_element(),
        };
        let backdrop = t.text.opacity(0.92);
        let caption = |picture: &Picture| {
            let size = picture.size.map(|(width, height)| format!("{width}\u{d7}{height} \u{b7} ")).unwrap_or_default();
            div()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_muted)
                .child(format!("{size}{}", size_label(picture.bytes)))
        };
        let tile = |picture: &Picture, (width, height): (f32, f32)| {
            div()
                .w(px(width))
                .h(px(height))
                .rounded(px(8.))
                .overflow_hidden()
                .bg(backdrop)
                .child(img(picture.image.clone()).size_full().object_fit(ObjectFit::Contain))
        };
        let missing = |what: &'static str| {
            div()
                .w(px(TILE.0))
                .h(px(TILE.1))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(what)
        };
        let both = matches!(pictures, [Some(_), Some(_)]);
        let shown = match (mode, pictures) {
            (PictureMode::Swipe | PictureMode::Onion, [Some(old), Some(new)]) => {
                let over = match mode {
                    // The new picture right of the pointer, the old one left of it.
                    PictureMode::Swipe => div().absolute().top_0().right_0().h_full().w(px(STAGE.0 * (1. - at))).overflow_hidden().child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .w(px(STAGE.0))
                            .h(px(STAGE.1))
                            .bg(backdrop)
                            .child(img(new.image.clone()).size_full().object_fit(ObjectFit::Contain)),
                    ),
                    _ => div().absolute().inset_0().opacity(at).child(img(new.image.clone()).size_full().object_fit(ObjectFit::Contain)),
                };
                let weak = cx.weak_entity();
                let stage = div()
                    .id(("diff-picture-stage", serial))
                    .relative()
                    .w(px(STAGE.0))
                    .h(px(STAGE.1))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(backdrop)
                    .child(img(old.image.clone()).size_full().object_fit(ObjectFit::Contain))
                    .child(over)
                    .when(mode == PictureMode::Swipe, |this| {
                        this.child(div().absolute().top_0().h_full().left(px(STAGE.0 * at)).w(px(1.)).bg(t.accent))
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let weak = weak.clone();
                                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                    if phase == DispatchPhase::Bubble && bounds.contains(&event.position) {
                                        let at =
                                            (f32::from(event.position.x - bounds.origin.x) / f32::from(bounds.size.width)).clamp(0., 1.);
                                        let _ = weak.update(cx, |this, cx| this.picture_at(id, at, cx));
                                    }
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    );
                v_flex()
                    .gap(px(6.))
                    .child(stage)
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(match mode {
                        PictureMode::Swipe => "Before is left of the line, after is right of it. Move the pointer across.",
                        _ => "Before, with after over it: fainter to the left, full to the right. Move the pointer across.",
                    }))
                    .into_any_element()
            }
            _ => h_flex()
                .gap(px(16.))
                .items_start()
                .children(pictures.iter().zip(["No picture before", "No picture after"]).map(|(picture, none)| match picture {
                    Some(picture) => v_flex().gap(px(6.)).child(tile(picture, TILE)).child(caption(picture)).into_any_element(),
                    None => missing(none).into_any_element(),
                }))
                .into_any_element(),
        };
        let segment = |label: &'static str, this_mode: PictureMode, cx: &mut Context<Self>| {
            let active = mode == this_mode;
            div()
                .id((label, serial))
                .h(px(22.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(if active { t.text } else { t.text_muted })
                .when(active, |this| this.bg(t.hover_bg))
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_picture_mode(id, this_mode, cx)))
        };
        row.child(shown)
            .child(div().flex_1())
            .when(both, |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .p(px(2.))
                        .gap(px(2.))
                        .rounded(px(8.))
                        .bg(t.shadow.opacity(0.4))
                        .child(segment("Side by side", PictureMode::SideBySide, cx))
                        .child(segment("Swipe", PictureMode::Swipe, cx))
                        .child(segment("Onion", PictureMode::Onion, cx)),
                )
            })
            .into_any_element()
    }

    fn set_picture_mode(&mut self, id: FileId, mode: PictureMode, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        self.anchored(|this| {
            this.files[place].picture_mode = mode;
            this.files[place].picture_at = 0.5;
            this.lay_out(place, cx);
        });
        cx.notify();
    }

    fn picture_at(&mut self, id: FileId, at: f32, cx: &mut Context<Self>) {
        if let Some(place) = self.place(id)
            && self.files[place].picture_at != at
        {
            self.files[place].picture_at = at;
            cx.notify();
        }
    }

    /// The row above the first file while the change is being read.
    pub(crate) fn status_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let set = self.change_set().read(cx);
        let progress = set.progress();
        let listing = matches!(set.state(), LoadState::Loading);
        let done = if progress.known == 0 { 0. } else { progress.read as f32 / progress.known as f32 };
        h_flex()
            .size_full()
            .block_mouse_except_scroll()
            .px(px(12.))
            .gap(px(9.))
            .border_b_1()
            .border_color(t.border)
            .child(crate::kit::spinner(14., t.accent))
            .child(div().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).child("Reading the change"))
            .when(!listing, |this| {
                this.child(div().text_size(px(12.)).text_color(t.text_muted).child(format!(
                    "{} of {}",
                    count_label(progress.read),
                    plural(progress.known, "file", "files")
                )))
            })
            .child(div().flex_1())
            .child(
                div()
                    .w(px(64.))
                    .h(px(4.))
                    .rounded(px(2.))
                    .bg(t.text.opacity(0.08))
                    .child(div().h_full().w(px(64. * done)).rounded(px(2.)).bg(t.accent)),
            )
            .into_any_element()
    }

    /// What shows instead of files: nothing changed, the change is still
    /// being listed, or it could not be read.
    pub(crate) fn empty_state(&self, state: &LoadState, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let set = self.change_set().read(cx);
        let center = v_flex().absolute().inset_0().items_center().justify_center().gap(px(8.)).occlude();
        let tile = |icon: IconName, color: Hsla| {
            div()
                .size(px(40.))
                .mb(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(12.))
                .bg(t.text.opacity(0.05))
                .child(Icon::new(icon).size(px(18.)).text_color(color))
        };
        let title = |text: &'static str| div().font_weight(FontWeight::MEDIUM).text_size(px(14.)).child(text);
        let detail = |text: SharedString| div().max_w(px(460.)).text_center().text_size(px(12.5)).text_color(t.text_muted).child(text);
        match state {
            LoadState::Loading => center
                .child(tile(IconName::GitCompare, t.text_muted))
                .child(title("Reading the change"))
                .child(detail(format!("{} against {}", set.title(), set.against()).into()))
                .into_any_element(),
            LoadState::Failed(message) => {
                let set = self.change_set().clone();
                center
                    .child(tile(IconName::TriangleAlert, t.warning))
                    .child(title("This change could not be read"))
                    .child(detail(message.clone()))
                    .child(
                        text_button("diff-reload", Some(IconName::RotateCw), "Try again", &t)
                            .mt(px(8.))
                            .on_click(move |_, _, cx| set.update(cx, |set, cx| set.refresh(cx))),
                    )
                    .into_any_element()
            }
            LoadState::Ready => {
                // An agent's change with edits and no file left: each was
                // kept or undone. A held change merged or thrown away says
                // which.
                let settled = set.range().is_some_and(|range| range.total > 0);
                let (heading, text): (&'static str, SharedString) = if let Some(closed) = set.closed() {
                    closed
                } else if settled {
                    ("Nothing left to decide", "Every change here was kept or undone.".into())
                } else {
                    ("No changes", format!("{} is the same as {}.", set.title(), set.against()).into())
                };
                center
                    .child(tile(IconName::GitCompare, t.text_muted))
                    .child(title(heading))
                    .child(detail(text))
                    .children(self.empty_slot.clone().map(|slot| div().mt(px(8.)).child(slot(window, cx))))
                    .into_any_element()
            }
        }
    }

    /// The pill that says files changed below what is being read.
    pub(crate) fn news_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.news == 0 {
            return None;
        }
        let t = tokens(cx);
        let hover = t.accent.opacity(0.14);
        Some(
            h_flex()
                .absolute()
                .bottom(px(14.))
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    h_flex()
                        .id("diff-news")
                        .occlude()
                        .h(px(26.))
                        .px(px(12.))
                        .gap(px(7.))
                        .rounded(px(20.))
                        .bg(t.popover_bg)
                        .border_1()
                        .border_color(t.accent.opacity(0.55))
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .text_size(px(12.))
                        .child(Icon::new(IconName::ArrowDown).size(px(12.)).text_color(t.accent))
                        .child(format!("{} below", plural(self.news, "file changed", "files changed")))
                        .child(key_hint("End", &t))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show_news(cx))),
                )
                .into_any_element(),
        )
    }
}

impl DiffSurface {
    /// Where a file's note or pictures start: under the code of unified,
    /// past its two number columns.
    fn text_inset(&self) -> f32 {
        LANE + 2. * NUMBER + EDGE + CODE_GAP
    }
}

/// Placeholder rows for a file whose text is still being read.
fn skeleton(t: &Tokens, cx: &App) -> AnyElement {
    const WIDTHS: [f32; 4] = [190., 250., 120., 210.];
    let bar = |width: f32| div().w(px(width)).h(px(7.)).rounded(px(3.5)).bg(t.text.opacity(0.065));
    let number = || h_flex().w(px(NUMBER)).justify_end().pr(px(8.)).child(bar(18.));
    let rows = v_flex().size_full().block_mouse_except_scroll().children(WIDTHS.map(|width| {
        h_flex()
            .h(px(LINE_HEIGHT))
            .child(div().w(px(LANE)))
            .child(number())
            .child(number())
            .child(div().w(px(EDGE + CODE_GAP)))
            .child(bar(width))
    }));
    if motion::pace(cx) == Pace::Fast || cx.reduce_motion() {
        return rows.into_any_element();
    }
    rows.with_animation("diff-skeleton", Animation::new(Duration::from_millis(1200)).repeat(), |rows, phase| {
        rows.opacity(0.55 + 0.45 * (1. - (2. * phase - 1.).abs()))
    })
    .into_any_element()
}
