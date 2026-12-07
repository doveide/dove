//! Editor's own pieces: Tab size as the project's `.editorconfig` sets it.

use std::path::Path;

use gpui_kit::*;

use crate::{
    pages::settings::kit,
    panes::{PaneDeps, file::prefs},
    settings::store::RowCx,
    theme::tokens,
};

/// The indent the `.editorconfig` at `root` gives its files, if it says any
/// (asked for a file in the project's top folder).
fn editorconfig_indent(root: &Path) -> Option<(usize, bool, std::path::PathBuf)> {
    let (indent, source) = prefs::editorconfig_of(&root.join("_"));
    let source = source?;
    Some((indent.size.unwrap_or(0), indent.tabs.unwrap_or(false), source))
}

/// "dove: from .editorconfig" beside Tab size, when the project's
/// `.editorconfig` sets the indent.
pub fn tab_size_marker(row: &RowCx) -> Option<String> {
    editorconfig_indent(row.root.as_deref()?).map(|_| "from .editorconfig".to_string())
}

/// Tab size in a project's scope: what its `.editorconfig` says, with Edit
/// .editorconfig, else the kit's row.
pub fn tab_size_project_row(row: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let Some((size, tabs, source)) = row.root.as_deref().and_then(editorconfig_indent) else {
        return kit::project_default_row(row, cx);
    };
    let t = tokens(cx);
    let value = match (size, tabs) {
        (0, true) => "tabs".to_string(),
        (0, false) => "spaces".to_string(),
        (size, true) => format!("tabs of {size}"),
        (size, false) => format!("{size} spaces"),
    };
    let label = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(kit::label(row.setting.label, &t))
        .child(div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(value));
    let edit = kit::outline_button("edit-editorconfig", "Edit .editorconfig", &t, move |window, cx| {
        let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
        let path = source.clone();
        workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
    });
    kit::row(
        div().flex().flex_col().gap(px(3.)).child(label).child(kit::description("From .editorconfig in this project.", &t)),
        Some(edit.into_any_element()),
    )
    .into_any_element()
}

/// Settings › Editor › Languages: every language's server and Node.js.
pub fn languages(_: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    window
        .use_keyed_state("editor-language-servers", cx, super::languages::LanguageServersPage::new)
        .into_any_element()
}
