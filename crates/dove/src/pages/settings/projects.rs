//! Settings › Projects (frame "Dove IDE · Settings · Projects"): the
//! projects opened in dove, newest first, each with how many settings it
//! changes for itself and Open; then what the shown project changes
//! (its `.dove/settings.json`), each with Reset.

use std::path::{Path, PathBuf};

use dove_os::paths::same_path;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::rows;
use crate::kit;
use crate::{
    display_fmt::{ago, seconds_since},
    panes::PaneDeps,
    settings::{
        registry::{Choice, Control, Def, Page, PageDef, Setting},
        store::{self, RowCx, Scope},
    },
    theme::{Tokens, tokens},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Projects,
    title: "Projects",
    subtitle: "Your projects and the settings each one changes for itself.",
    icon: IconName::FolderOpen,
    settings: SETTINGS,
};

pub const SETTINGS: &[Setting] = &[
    Setting::new("projects.header", Page::Projects, "Projects", "Add a project", Def::Null, Control::Header(projects_header)),
    Setting::new("projects.list", Page::Projects, "Projects", "Projects", Def::Null, Control::Block(project_list))
        .words("recent folders open add"),
    Setting::new(
        "projects.changes.header",
        Page::Projects,
        "Project settings",
        "Project settings",
        Def::Null,
        Control::Header(changes_header),
    ),
    Setting::new(
        "projects.changes",
        Page::Projects,
        "Project settings",
        "Settings this project changes",
        Def::Null,
        Control::Block(project_changes),
    )
    .words(".dove/settings.json override reset project only"),
    Setting::new("projects.changes.note", Page::Projects, "Project settings", "", Def::Null, Control::NoteWith(saved_note)),
    Setting::new("projects.own", Page::Projects, "Project settings", "Its own flows and rules", Def::Null, Control::Block(own_files))
        .words("trust .dove flows triggers permissions.json rules own allow"),
    Setting::new(
        crate::projects::close_agents::SETTING,
        Page::Projects,
        "Closing a window",
        "Agents still working",
        Def::Str("ask"),
        Control::Select(&[
            Choice::new(Def::Str("ask"), "Ask each time"),
            Choice::new(Def::Str("keep"), "Keep them working").desc("Dove stays in the tray and tells you when they need you"),
            Choice::new(Def::Str("pause"), "Pause them").desc("They pick up when the project opens again (after a quit, with Resume)"),
            Choice::new(Def::Str("stop"), "Stop them").desc("What they've done so far is kept to review"),
        ]),
    )
    .desc("What closing the window, or its last project, or quitting does with them")
    .words("close quit agents tray pause stop keep"),
];

/// The window's shown project, if any.
fn shown_root(cx: &App) -> Option<PathBuf> {
    let deps = cx.try_global::<PaneDeps>()?;
    let project = deps.project.read(cx);
    (!project.is_none()).then(|| project.root().to_path_buf())
}

/// The projects to list: the shown one first, then the open and recent
/// ones, newest first, each once.
fn listed(shown: Option<&Path>) -> Vec<(PathBuf, Option<i64>)> {
    let stored = crate::settings::state::read(|stored| stored.projects.clone());
    let mut out: Vec<(PathBuf, Option<i64>)> = Vec::new();
    if let Some(shown) = shown {
        out.push((shown.to_path_buf(), None));
    }
    let mut recent = stored.recent.clone();
    recent.sort_by_key(|project| std::cmp::Reverse(project.opened));
    for project in recent {
        if !out.iter().any(|(path, _)| same_path(path, &project.path)) {
            out.push((project.path, Some(project.opened)));
        }
    }
    for path in stored.open {
        if !out.iter().any(|(listed, _)| same_path(listed, &path)) {
            out.push((path, None));
        }
    }
    out
}

fn header_row(title: impl Into<SharedString>, action: AnyElement, t: &Tokens) -> AnyElement {
    div()
        .flex()
        .items_center()
        .w_full()
        .px(px(4.))
        .child(
            div()
                .flex_1()
                .text_size(px(12.5))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_secondary)
                .child(title.into()),
        )
        .child(action)
        .into_any_element()
}

fn projects_header(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let add = div()
        .id("add-project")
        .flex()
        .items_center()
        .gap(px(5.))
        .pl(px(8.))
        .pr(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .child(Icon::new(IconName::Plus).size(px(14.)).text_color(t.text))
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child("Add a project"))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::OpenFolder), cx))
        .into_any_element();
    header_row("Projects", add, &t)
}

/// "3 project settings".
fn count_label(n: usize) -> String {
    if n == 1 { "1 project setting".to_string() } else { format!("{n} project settings") }
}

fn project_list(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let shown = shown_root(cx);
    let now = crate::projects::status::now_secs();
    let projects = listed(shown.as_deref());
    let last = projects.len().saturating_sub(1);
    div()
        .flex()
        .flex_col()
        .w_full()
        .children(projects.into_iter().enumerate().map(|(ix, (path, opened))| {
            let current = shown.as_deref().is_some_and(|shown| same_path(shown, &path));
            let name = rows::project_name(&path);
            let when = if current {
                "now".to_string()
            } else {
                opened.map_or_else(|| "open".to_string(), |opened| ago(seconds_since(opened, now)))
            };
            let place = crate::panes::home_relative(&path);
            let changes = store::project_values(&path).len();
            let open_path = path.clone();
            div()
                .id(ix)
                .flex()
                .items_center()
                .gap(px(16.))
                .w_full()
                .px(px(14.))
                .py(px(10.))
                .when(current, |this| this.bg(crate::theme::with_alpha(t.blue, 0x14)))
                .when(ix < last, |this| this.border_b_1().border_color(t.border_subtle))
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
                                .gap(px(6.))
                                .child(Icon::new(IconName::FolderOpen).size(px(14.)).text_color(if current {
                                    t.blue
                                } else {
                                    t.text_secondary
                                }))
                                .child(kit::label(name, &t)),
                        )
                        .child(kit::description(format!("{place} \u{b7} {when}"), &t).truncate()),
                )
                .when(changes > 0, |this| {
                    this.child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.yellow).child(count_label(changes)))
                })
                .when(current, |this| {
                    this.child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child("open in this window"))
                })
                .when(!current, |this| {
                    this.child(kit::outline_button(ElementId::Name(format!("open-project-{ix}").into()), "Open", &t, move |window, cx| {
                        crate::projects::open_project(open_path.clone(), window, cx)
                    }))
                })
                .into_any_element()
        }))
        .into_any_element()
}

fn changes_header(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let Some(root) = shown_root(cx) else {
        return header_row("No project is open", div().into_any_element(), &t);
    };
    let name = rows::project_name(&root);
    if !store::has_project_settings(&root) {
        return header_row(format!("{name} is on an SSH host"), div().into_any_element(), &t);
    }
    let file = store::project_file(&root);
    let open = kit::link("open-project-settings", "Open .dove/settings.json", 12., &t, move |window, cx| {
        let file = file.clone();
        if !file.exists() {
            // An empty object to start from.
            if let Err(err) = crate::settings::write_json(&file, &Value::Object(Default::default())) {
                log::warn!("could not create {}: {err:#}", file.display());
                return;
            }
        }
        if let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) {
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.open_file(file, window, cx));
            });
        }
    })
    .into_any_element();
    header_row(format!("{name} changes these settings"), open, &t)
}

/// What a project's value says next to the everywhere value.
fn everywhere_note(setting: &Setting, own: &Value) -> String {
    let everywhere = store::value(setting.id, None);
    match (setting.adds, own, &everywhere) {
        (true, Value::Array(_), Value::Array(base)) => format!("Added to the {} from everywhere", base.len()),
        _ => format!("Everywhere else: {}", setting.describe(&everywhere)),
    }
}

/// A project's own value as the row's right side says it.
fn own_value(setting: &Setting, own: &Value) -> String {
    match (setting.adds, own) {
        (true, Value::Array(items)) => format!(
            "+ {}",
            items.iter().map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_string)).collect::<Vec<_>>().join(", ")
        ),
        _ => setting.describe(own),
    }
}

fn project_changes(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let Some(root) = shown_root(cx) else {
        return kit::plain_row("Open a project to see the settings it changes.", None, None, &t).into_any_element();
    };
    let name = rows::project_name(&root);
    if !store::has_project_settings(&root) {
        return kit::plain_row(
            "dove can't keep this project's own settings on the host yet: every setting applies to it as to all projects.",
            None,
            None,
            &t,
        )
        .into_any_element();
    }
    let values = store::project_values(&root);
    if values.is_empty() {
        return kit::plain_row(
            format!("{name} changes no settings"),
            Some(format!("Pick \u{201c}{name} only\u{201d} in Applies to, then change a setting: it applies only here.").into()),
            None,
            &t,
        )
        .into_any_element();
    }
    let last = values.len() - 1;
    div()
        .flex()
        .flex_col()
        .w_full()
        .children(values.into_iter().enumerate().map(|(ix, (setting, own))| {
            let page = setting.page.def().title;
            let root = root.clone();
            div()
                .w_full()
                .when(ix < last, |this| this.border_b_1().border_color(t.border_subtle))
                .child(kit::plain_row(
                    format!("{page} \u{203a} {}", setting.label),
                    Some(everywhere_note(setting, &own).into()),
                    Some(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(10.))
                            .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(own_value(setting, &own)))
                            .child(kit::link(
                                ElementId::Name(format!("project-reset-{}", setting.id).into()),
                                "Reset",
                                12.5,
                                &t,
                                move |_, cx| store::set(setting.id, &Scope::Project(root.clone()), None, cx),
                            ))
                            .into_any_element(),
                    ),
                    &t,
                ))
                .into_any_element()
        }))
        .into_any_element()
}

/// The note under the project's settings.
pub fn saved_note(cx: &App) -> Option<String> {
    let root = shown_root(cx).filter(|root| store::has_project_settings(root))?;
    let name = rows::project_name(&root);
    Some(format!("Saved in .dove/settings.json inside the project, so everyone working on {name} gets them."))
}

/// Whether the shown project's own flows start on their own and its rules
/// let agents work without asking (the user's answer, kept outside it).
fn own_files(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let (Some(root), Some(agent_dir)) = (shown_root(cx), dove_agents::native::agent_dir()) else {
        return div().into_any_element();
    };
    let on = dove_agent::permissions::trust::trusted(Some(&agent_dir), &root);
    let name = rows::project_name(&root);
    let toggle = kit::toggle("project-own-files", on, &t, move |on, window, cx| {
        crate::pages::flows::project_trust::answer(&root, on, cx);
        window.refresh();
    });
    kit::plain_row(
        format!("Use {name}'s own flows and rules"),
        Some("Flows in its .dove folder may start on their own, and its rules may let agents work without asking. Off: only its Never rules apply.".into()),
        Some(toggle.into_any_element()),
        &t,
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn counts_read_as_words() {
        assert_eq!(count_label(1), "1 project setting");
        assert_eq!(count_label(3), "3 project settings");
    }
}
