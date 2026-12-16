//! The Binary view with no document open (state 1, "Nothing open yet"):
//! drop a file, pick one, take one from the project, or reopen one of the
//! binaries opened here before (RECENT, kept per project on this
//! computer).

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::{
    actions::OpenBinaryFile,
    kit::{Control as _, MenuItem},
    palette::keys_for,
    panes::{file_icon, skin::menus},
    settings,
    theme::tokens,
    workspace::Workspace,
};

/// How many binaries RECENT keeps, and lists.
const KEPT: usize = 12;
const LISTED: usize = 3;
/// How many of the project's binaries From this project lists.
const FROM_PROJECT: usize = 20;

/// A binary opened in the project, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub path: PathBuf,
    /// Seconds since the Unix epoch.
    pub opened: u64,
}

/// Where the project at `root` keeps its RECENT list.
fn recent_path(root: &Path) -> PathBuf {
    let layout = settings::layout_path(root);
    settings::config_dir().join("binary-recent").join(layout.file_name().unwrap_or_default())
}

/// The binaries opened in the project at `root`, the latest first.
pub fn load_recent(root: &Path) -> Vec<Recent> {
    std::fs::read(recent_path(root)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// `path` was opened in the project at `root`: first in its list, which is
/// saved, and handed back.
pub fn remember(root: &Path, recent: &mut Vec<Recent>, path: &Path) {
    let opened = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    put_first(recent, Recent { path: path.to_path_buf(), opened });
    if let Err(error) = settings::write_json(&recent_path(root), recent) {
        log::warn!("could not save the recent binaries: {error:#}");
    }
}

fn put_first(recent: &mut Vec<Recent>, entry: Recent) {
    recent.retain(|other| other.path != entry.path);
    recent.insert(0, entry);
    recent.truncate(KEPT);
}

/// "yesterday", "2 days ago", "last week", as the design says when.
fn when(opened: u64, now: u64) -> String {
    let days = now.saturating_sub(opened) / 86_400;
    match days {
        0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        2..=6 => format!("{days} days ago"),
        7..=13 => "last week".to_owned(),
        14..=29 => format!("{} weeks ago", days / 7),
        30..=59 => "last month".to_owned(),
        _ => format!("{} months ago", days / 30),
    }
}

/// The folder a recent binary sits in, as RECENT names it ("samples").
fn folder(path: &Path) -> String {
    path.parent().and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The project's files the engine can read, by their name: programs,
/// libraries, packages, objects.
pub fn is_binary_name(path: &str) -> bool {
    const KINDS: [&str; 16] =
        ["exe", "dll", "sys", "efi", "so", "dylib", "o", "obj", "ko", "elf", "wasm", "apk", "dex", "jar", "class", "ipsw"];
    Path::new(path).extension().and_then(|ext| ext.to_str()).is_some_and(|ext| KINDS.iter().any(|kind| ext.eq_ignore_ascii_case(kind)))
}

/// The empty Binary view (its dock's centre with nothing in it).
pub(crate) fn render(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let Some(this) = workspace.upgrade() else {
        return Empty.into_any_element();
    };
    let (root, recent, project_files) = {
        let workspace = this.read(cx);
        let root = workspace.project_root(cx);
        let files = workspace.project().read(cx).files().clone();
        (root, workspace.binary_recent().to_vec(), files)
    };
    let menu = menus::slot("binary-home-menu".into(), window, cx);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
    let open_keys = keys_for(&OpenBinaryFile, cx);

    let open_file = h_flex()
        .id("binary-home-open")
        .gap(px(6.))
        .px(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(t.text)
        .cursor_pointer()
        .control(accesskit::Role::Button, "Open a file…", &t)
        .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.chrome_bg).child("Open a file…"))
        .children(open_keys.map(|keys| div().font_family(t.mono_font.clone()).text_size(px(10.5)).text_color(t.text_faint).child(keys)))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenBinaryFile), cx));

    let from_project = {
        let workspace = workspace.clone();
        let slot = menu.clone();
        let root = root.clone();
        h_flex()
            .id("binary-home-project")
            .gap(px(6.))
            .px(px(9.))
            .py(px(3.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.veil(0x24))
            .cursor_pointer()
            .hover(|button| button.bg(t.veil(0x0a)))
            .control(accesskit::Role::Button, "From this project", &t)
            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("From this project"))
            .on_click(move |event, window, cx| {
                let found: Vec<&String> = project_files.iter().filter(|file| is_binary_name(file)).take(FROM_PROJECT).collect();
                let items: Vec<MenuItem> = match found.is_empty() {
                    true => vec![MenuItem::new("No programs or libraries in this project").disabled(true)],
                    false => found
                        .into_iter()
                        .map(|file| {
                            let path = root.join(file);
                            let workspace = workspace.clone();
                            MenuItem::new(file.replace('\\', "/")).icon(IconName::Binary).on_select(move |window, cx| {
                                let path = path.clone();
                                let _ = workspace.update(cx, |workspace, cx| workspace.open_in_binary(path, window, cx));
                            })
                        })
                        .collect(),
                };
                menus::open(&slot, 1, items, event.position() + point(px(0.), px(14.)), Anchor::TopLeft, 320., window, cx);
            })
    };

    let rows = recent.iter().filter(|recent| recent.path.is_file()).take(LISTED).enumerate().map(|(ix, recent)| {
        let name = recent.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let detail = format!("{} · {}", folder(&recent.path), when(recent.opened, now));
        let path = recent.path.clone();
        let workspace = workspace.clone();
        h_flex()
            .id(("binary-home-recent", ix))
            .w_full()
            .h(px(26.))
            .gap(px(8.))
            .px(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|row| row.bg(t.veil(0x0a)))
            .control(accesskit::Role::Button, name.clone(), &t)
            .child(file_icon(&recent.path, t.text_muted, &t).size(px(14.)))
            .child(div().text_size(px(12.5)).text_color(t.text).child(name))
            .child(div().flex_1())
            .child(div().text_size(px(11.5)).text_color(t.text_faint).child(detail))
            .on_click(move |_, window, cx| {
                let path = path.clone();
                let _ = workspace.update(cx, |workspace, cx| workspace.open_in_binary(path, window, cx));
            })
    });
    let rows: Vec<_> = rows.collect();

    let drop_into = workspace.clone();
    div()
        .id("binary-home")
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(t.panel_bg)
        .on_drop(move |paths: &ExternalPaths, window, cx| {
            for path in paths.paths() {
                let path = path.clone();
                let _ = drop_into.update(cx, |workspace, cx| workspace.open_in_binary(path, window, cx));
            }
        })
        .child(
            v_flex()
                .w(px(446.))
                .gap(px(12.))
                .pt(px(18.))
                .px(px(10.))
                .pb(px(10.))
                .items_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(44.))
                        .rounded(px(10.))
                        .bg(t.veil(0x0d))
                        .child(Icon::new(IconName::Binary).size(px(22.)).text_color(t.text_secondary)),
                )
                .child(
                    div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Open a binary to read its code"),
                )
                .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Drop a file here, or pick one. Nothing in it runs."))
                .child(h_flex().gap(px(8.)).child(open_file).child(from_project))
                .when(!rows.is_empty(), |column| {
                    column.child(
                        v_flex()
                            .w_full()
                            .gap(px(1.))
                            .pt(px(10.))
                            .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint).child("RECENT"))
                            .children(rows),
                    )
                }),
        )
        .children(menus::overlay(&menu, cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn recent_keeps_the_latest_first_once_each() {
        let mut recent = Vec::new();
        for (ix, name) in ["a.exe", "b.dll", "a.exe"].into_iter().enumerate() {
            put_first(&mut recent, Recent { path: PathBuf::from(name), opened: ix as u64 });
        }
        let names: Vec<_> = recent.iter().map(|recent| recent.path.to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a.exe", "b.dll"]);
        for ix in 0..20 {
            put_first(&mut recent, Recent { path: PathBuf::from(format!("{ix}.so")), opened: 0 });
        }
        assert_eq!(recent.len(), KEPT);
    }

    #[test]
    fn when_reads_as_the_design_does() {
        let day = 86_400;
        let now = 100 * day;
        assert_eq!(when(now - 10, now), "today");
        assert_eq!(when(now - day, now), "yesterday");
        assert_eq!(when(now - 2 * day, now), "2 days ago");
        assert_eq!(when(now - 8 * day, now), "last week");
        assert_eq!(folder(Path::new("/work/samples/app.exe")), "samples");
        assert!(is_binary_name("bin/app.exe") && is_binary_name("lib/libz.SO") && !is_binary_name("src/main.rs"));
    }
}
