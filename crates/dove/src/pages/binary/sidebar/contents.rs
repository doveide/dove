//! A package's contents in place of the function list (D1 "Inside an
//! Android app", D2 "Inside an iPhone update", state 18 "Discs, consoles
//! and firmware"): what it holds on the status line, the filter, the
//! header `CONTENTS ⌄`, then the tree of its parts. The rows come from
//! `pages::binary::package`; a click opens the part (a folder folds).

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::parts;
use crate::{
    kit::Control as _,
    pages::binary::package::{Contents, Row, RowIcon},
    theme::Tokens,
};

/// What a row's icon is in the design: a file type's (`ft/…`), the console
/// program's, a lucide one, or the lock (yellow when the part needs a key).
pub(super) enum Glyph {
    /// The file-type icon a file of this name gets.
    File(String),
    /// A console's program (an Xbox `default.xbe`): the console file-type
    /// icon, which no file name gives.
    Console,
    Lucide(IconName),
    Lock {
        warning: bool,
    },
}

/// The design's glyph for a row (D1, D2, state 18).
pub(super) fn glyph(row: &Row) -> Glyph {
    let file = |name: &str| Glyph::File(name.to_owned());
    match row.icon {
        RowIcon::Manifest | RowIcon::Resources | RowIcon::Gear => file("AndroidManifest.xml"),
        RowIcon::Dex => file("classes.dex"),
        RowIcon::Library => file("lib.so"),
        RowIcon::Disc => file("disc.iso"),
        RowIcon::Terminal => Glyph::Console,
        RowIcon::File => file(row.label.as_ref()),
        RowIcon::Package | RowIcon::Folder => Glyph::Lucide(IconName::Folder),
        RowIcon::Class | RowIcon::Kext => Glyph::Lucide(IconName::Box),
        RowIcon::Method => Glyph::Lucide(IconName::SquareFunction),
        RowIcon::Kernelcache => Glyph::Lucide(IconName::Cpu),
        RowIcon::Kexts => Glyph::Lucide(IconName::Boxes),
        RowIcon::Chip => Glyph::Lucide(IconName::Microchip),
        RowIcon::Shield => Glyph::Lucide(IconName::Shield),
        RowIcon::ShieldCheck => Glyph::Lucide(IconName::ShieldCheck),
        RowIcon::Tree => Glyph::Lucide(IconName::ListTree),
        RowIcon::Volume => Glyph::Lucide(IconName::HardDrive),
        RowIcon::Locked => Glyph::Lock { warning: row.warning },
        RowIcon::Image => Glyph::Lucide(IconName::Image),
        RowIcon::Sound => Glyph::Lucide(IconName::AudioLines),
    }
}

/// The row's icon, drawn: file types at 14px, lucide at 13.
fn icon(row: &Row, t: &Tokens) -> Icon {
    match glyph(row) {
        Glyph::File(name) => crate::panes::file_icon(std::path::Path::new(&name), t.text_muted, t).size(px(14.)),
        Glyph::Console => Icon::default().path("icons/filetypes/console.svg").size(px(14.)).text_color(t.filetype.console),
        Glyph::Lucide(name) => Icon::new(name).size(px(13.)).text_color(t.text_muted),
        Glyph::Lock { warning } => Icon::new(IconName::Lock).size(px(13.)).text_color(if warning { t.yellow } else { t.text_muted }),
    }
}

/// How far a row at `depth` is indented: 14px a level (D1's
/// `com.example.notes > sync > SyncService > onReceive`), at most ten.
pub(super) fn indent(depth: usize) -> f32 {
    14. * depth.min(10) as f32
}

/// One row of the tree: 14px a level, a chevron when it folds, the icon,
/// the label and a faint fact at the end.
fn row(contents: &Entity<Contents>, row: &Row, ix: usize, t: &Tokens) -> AnyElement {
    let chevron: AnyElement = if row.expandable {
        let (contents, id) = (contents.clone(), row.id.clone());
        div()
            .id(("binary-contents-fold", ix))
            .flex_none()
            .w(px(11.))
            .flex()
            .justify_center()
            .child(
                Icon::new(if row.expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(px(if row.expanded { 11. } else { 10. }))
                    .text_color(t.text_muted),
            )
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                contents.update(cx, |contents, cx| contents.toggle(&id, cx));
            })
            .into_any_element()
    } else {
        div().flex_none().w(px(12.)).into_any_element()
    };
    let (contents, id) = (contents.clone(), row.id.clone());
    parts::row_frame(("binary-contents-row", ix), indent(row.depth), row.selected, t)
        .gap(px(6.))
        .control(accesskit::Role::TreeItem, row.label.clone(), t)
        .aria_level(row.depth + 1)
        .aria_selected(row.selected)
        .when(row.expandable, |this| this.aria_expanded(row.expanded))
        .child(chevron)
        .child(icon(row, t).flex_none())
        .child(parts::name_cell(row.label.clone(), t.text, row.selected))
        .when(row.loading, |this| this.child(crate::kit::spinner(10., t.text_faint)))
        .child(div().flex_1())
        .children(row.detail.clone().map(|detail| parts::detail_cell(detail, t)))
        .on_click(move |_, window, cx| contents.update(cx, |contents, cx| contents.open(&id, window, cx)))
        .into_any_element()
}

/// The status line, header and tree of `contents` (the filter field is
/// the Functions tab's, passed in).
pub(super) fn render(contents: &Entity<Contents>, field: Div, t: &Tokens, cx: &App) -> AnyElement {
    let data = contents.read(cx);
    let header = parts::list_header(parts::header_menu("Contents", None, t).into_any_element(), None, t);
    let rows: Vec<AnyElement> = data.rows().iter().enumerate().map(|(ix, entry)| row(contents, entry, ix, t)).collect();
    v_flex()
        .id("binary-contents")
        .size_full()
        .child(parts::status_line(Some(parts::status_icon(IconName::PackageOpen, 12., t.text_muted)), data.summary(), t))
        .child(field)
        .child(header)
        .child(
            div()
                .id("binary-contents-tree")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(v_flex().w_full().px(px(6.)).gap(px(1.)).children(rows)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::binary::package::contents::RowId;
    use std::prelude::rust_2024::test;

    fn row(label: &str, depth: usize, icon: RowIcon, warning: bool) -> Row {
        Row {
            id: RowId(label.to_owned().into()),
            depth,
            label: label.to_owned().into(),
            detail: None,
            icon,
            expandable: false,
            expanded: false,
            selected: false,
            loading: false,
            warning,
        }
    }

    #[test]
    fn an_apk_tree_reads_as_d1_draws_it() {
        // A synthetic APK: its manifest, a DEX with a package and a class,
        // a native library and the resources.
        assert!(
            matches!(glyph(&row("AndroidManifest.xml", 0, RowIcon::Manifest, false)), Glyph::File(name) if name == "AndroidManifest.xml")
        );
        assert!(matches!(glyph(&row("classes.dex", 0, RowIcon::Dex, false)), Glyph::File(name) if name == "classes.dex"));
        assert!(matches!(glyph(&row("com.example.notes", 1, RowIcon::Package, false)), Glyph::Lucide(IconName::Folder)));
        assert!(matches!(glyph(&row("SyncService", 3, RowIcon::Class, false)), Glyph::Lucide(IconName::Box)));
        assert!(matches!(glyph(&row("onReceive", 4, RowIcon::Method, false)), Glyph::Lucide(IconName::SquareFunction)));
        assert!(matches!(glyph(&row("libnotes.so", 1, RowIcon::Library, false)), Glyph::File(name) if name.ends_with(".so")));
        assert!(matches!(glyph(&row("res/raw/notes.bin", 1, RowIcon::File, false)), Glyph::File(name) if name == "res/raw/notes.bin"));
        assert_eq!(indent(0), 0.);
        assert_eq!(indent(4), 56.);
        assert_eq!(indent(40), 140., "deep trees stop indenting at ten levels");
    }

    #[test]
    fn an_update_tree_reads_as_d2_draws_it() {
        assert!(matches!(glyph(&row("kernelcache.release", 0, RowIcon::Kernelcache, false)), Glyph::Lucide(IconName::Cpu)));
        assert!(matches!(glyph(&row("214 kexts", 1, RowIcon::Kexts, false)), Glyph::Lucide(IconName::Boxes)));
        assert!(matches!(glyph(&row("Trust caches", 1, RowIcon::ShieldCheck, false)), Glyph::Lucide(IconName::ShieldCheck)));
        assert!(matches!(glyph(&row("Restore volume", 0, RowIcon::Locked, true)), Glyph::Lock { warning: true }));
    }

    #[test]
    fn a_disc_tree_reads_as_state_18_draws_it() {
        assert!(matches!(glyph(&row("SLUS_201.44.iso", 0, RowIcon::Disc, false)), Glyph::File(name) if name.ends_with(".iso")));
        assert!(matches!(glyph(&row("SLUS_201.44", 1, RowIcon::Chip, false)), Glyph::Lucide(IconName::Microchip)));
        assert!(matches!(glyph(&row("214 textures · 38 sounds", 1, RowIcon::Image, false)), Glyph::Lucide(IconName::Image)));
        assert!(matches!(glyph(&row("default.xbe", 1, RowIcon::Terminal, false)), Glyph::Console));
    }
}
