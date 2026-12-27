//! The editor with nothing open (frame "Code tab · empty, loading and error
//! states", "Editor · nothing open"): the empty tab bar, then recent files
//! and the main shortcuts, nothing else. A tab dragged onto it takes the
//! centre.

use std::{path::PathBuf, time::SystemTime};

use gpui_kit::component::{
    Placement,
    dock::{DockArea, DragPanel, InsertTarget, NodeId},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{CommandPalette, FileFinder, ToggleExplorer, ToggleSidebar},
    panes::{explorer::NewFile, file_icon, welcome},
    theme::{Tokens, tokens, with_alpha},
    workspace::Workspace,
};

/// The key context of the empty editor, where Ctrl N makes a file.
pub(crate) const KEY_CONTEXT: &str = "DoveEmptyEditor";

/// How many recent files it lists.
const RECENT: usize = 3;

pub(super) fn render(
    root: NodeId,
    area: WeakEntity<DockArea>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = tokens(cx);
    let recent: Vec<(PathBuf, PathBuf)> =
        workspace.upgrade().map(|workspace| workspace.read(cx).recent_files(RECENT, cx)).unwrap_or_default();
    // A big project still being read: what already works (147295's
    // "Opening a big project").
    let reading = workspace.upgrade().is_some_and(|workspace| welcome::reading_big(workspace.read(cx).project().read(cx)));
    let shortcuts: [(&'static str, Box<dyn Action>); 4] = [
        ("Find a file", Box::new(FileFinder)),
        ("Search, run a command, or ask AI", Box::new(CommandPalette)),
        ("New file", Box::new(NewFile)),
        ("Show or hide the sidebar", Box::new(ToggleSidebar)),
    ];
    let blue = with_alpha(t.blue, 0x29);
    let focus = window.use_keyed_state("dove-empty-centre-focus", cx, |_, cx| cx.focus_handle()).read(cx).clone();
    let workspace_new = workspace.clone();
    let workspace_drop = workspace.clone();
    div()
        .id("dove-empty-centre")
        // Its own keys (Ctrl N here makes a file, not a task).
        .key_context(KEY_CONTEXT)
        .track_focus(&focus)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| focus.focus(window, cx))
        .on_action(move |_: &NewFile, window, cx| {
            let _ = workspace_new.update(cx, |workspace, cx| workspace.new_file(window, cx));
        })
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .bg(t.panel_bg)
        .on_drop::<DragPanel>(move |drag, window, cx| {
            let target = InsertTarget::Split { node: root, placement: Placement::Right, size: None };
            super::drop::land(drag, target, &area, &workspace_drop, window, cx);
        })
        .drag_over::<DragPanel>(move |style, _, _, cx| if super::drop::over_side(cx) { style } else { style.bg(blue) })
        .child(div().flex_none().h(t.editor_bar()).w_full().bg(t.chrome_bg).border_b_1().border_color(t.border_subtle))
        .child(div().flex_1().flex().flex_col().items_center().justify_center().pb(px(30.)).map(|this| {
            if reading {
                this.child(welcome::reading_note(&t))
            } else {
                this.child(
                    div()
                        .w(px(320.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .when(!recent.is_empty(), |this| {
                            this.child(caps("Recent", &t))
                                .children(
                                    recent.into_iter().enumerate().map(|(ix, (path, shown))| recent_row(ix, path, shown, &workspace, &t)),
                                )
                                .child(div().h(px(12.)))
                        })
                        .child(caps("Shortcuts", &t))
                        .children(
                            shortcuts
                                .into_iter()
                                .enumerate()
                                .map(|(ix, (label, action))| shortcut_row(ix, label, action, &workspace, window, &t)),
                        ),
                )
            }
        }))
        .into_any_element()
}

/// "RECENT", "SHORTCUTS".
fn caps(label: &str, t: &Tokens) -> Div {
    div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child(label.to_uppercase())
}

fn recent_row(ix: usize, path: PathBuf, shown: PathBuf, workspace: &WeakEntity<Workspace>, t: &Tokens) -> impl IntoElement {
    let name: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
    let folder: SharedString = shown
        .parent()
        .map(|parent| parent.components().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect::<PathBuf>())
        .map(|parent| parent.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
        .into();
    let age = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok().map(age);
    let workspace = workspace.clone();
    div()
        .id(("dove-empty-recent", ix))
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(26.))
        .px(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(t.surface_hover))
        .child(file_icon(&path, t.text_muted, t).size(px(14.)))
        .child(div().text_size(px(12.5)).text_color(t.blue).child(name))
        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(folder))
        .child(div().flex_1())
        .children(age.map(|age| div().text_size(px(11.5)).text_color(t.text_faint).child(age)))
        .on_click(move |_, window, cx| {
            let path = path.clone();
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
        })
}

/// "2m", "1h", "3d": how long ago the file changed.
fn age(modified: SystemTime) -> SharedString {
    let secs = modified.elapsed().map_or(0, |elapsed| elapsed.as_secs());
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60).into(),
        3600..86_400 => format!("{}h", secs / 3600).into(),
        _ => format!("{}d", secs / 86_400).into(),
    }
}

fn shortcut_row(
    ix: usize,
    label: &'static str,
    action: Box<dyn Action>,
    workspace: &WeakEntity<Workspace>,
    window: &Window,
    t: &Tokens,
) -> impl IntoElement {
    // A new file is made in the Files tab, which has to show first.
    let new_file = action.partial_eq(&NewFile);
    let workspace = workspace.clone();
    // Looked up in this area's own context, wherever the focus is: Ctrl N
    // makes a file only here, and a focused terminal or editor would hide
    // it. Ctrl B is bound to ToggleExplorer too (the same toggle), after
    // ToggleSidebar, so it is ToggleExplorer's key that fires.
    let mut context = KeyContext::default();
    context.add(KEY_CONTEXT);
    let binding = window.highest_precedence_binding_for_action_in_context(action.as_ref(), context.clone()).or_else(|| {
        action
            .partial_eq(&ToggleSidebar)
            .then(|| window.highest_precedence_binding_for_action_in_context(&ToggleExplorer, context))
            .flatten()
    });
    let keys = binding
        .map(|binding| key_caps(&binding.keystrokes().iter().map(|key| key.inner().clone()).collect::<Vec<_>>()))
        .unwrap_or_default();
    div()
        .id(("dove-empty-shortcut", ix))
        .flex()
        .items_center()
        .gap(px(6.))
        .h(px(26.))
        .px(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(t.surface_hover))
        .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(label))
        .child(div().flex_1())
        .children(keys.into_iter().map(|key| {
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(t.surface_active)
                .border_1()
                .border_color(t.border_default)
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_secondary)
                .child(key)
        }))
        .on_click(move |_, window, cx| {
            if new_file {
                let _ = workspace.update(cx, |workspace, cx| workspace.new_file(window, cx));
            } else {
                window.dispatch_action(action.boxed_clone(), cx);
            }
        })
}

/// A binding's keys as caps: "Ctrl", "P".
pub(crate) fn key_caps(keystrokes: &[Keystroke]) -> Vec<SharedString> {
    let mut caps = Vec::new();
    for keystroke in keystrokes {
        let modifiers = &keystroke.modifiers;
        if modifiers.control {
            caps.push("Ctrl".into());
        }
        if modifiers.alt {
            caps.push("Alt".into());
        }
        if modifiers.shift {
            caps.push("Shift".into());
        }
        if modifiers.platform {
            caps.push(if cfg!(target_os = "macos") { "Cmd" } else { "Win" }.into());
        }
        let key = match keystroke.key.as_str() {
            "backtick" | "`" => "`".to_string(),
            key if key.chars().count() == 1 => key.to_uppercase(),
            key => {
                let mut chars = key.chars();
                chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
            }
        };
        caps.push(key.into());
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn a_binding_reads_as_its_caps() {
        let keys = key_caps(&[Keystroke::parse("ctrl-p").unwrap()]);
        assert_eq!(keys, vec![SharedString::from("Ctrl"), SharedString::from("P")]);
        let keys = key_caps(&[Keystroke::parse("ctrl-shift-escape").unwrap()]);
        assert_eq!(keys, vec![SharedString::from("Ctrl"), "Shift".into(), "Escape".into()]);
    }
}
