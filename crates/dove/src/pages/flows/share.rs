//! Share (the sheet's "Share: choose where the flow lives, or send it as a
//! file"): the flow editor's Share button and its popover. Where the flow
//! lives: just me (saved on this computer only) or this project
//! (`.dove/flows`, so anyone who clones the project gets it through git);
//! Export as a file, Copy as text, Copy its link on GitHub.

use std::{path::Path, rc::Rc};

use dove_flow::{BUILTIN_ID, Flow, FlowId, project, store::FlowStore};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{FlowsPage, data::FlowRef, git};
use crate::{
    project::NoticeLevel,
    theme::{tokens, with_alpha},
    workspace::notify,
};

/// What happens after the flow moved (the editor opens it where it is now).
pub type OnMoved = Rc<dyn Fn(FlowRef, &mut Window, &mut App)>;

/// The popover that is open, for which flow, where.
#[derive(Default)]
struct Open(Option<(FlowRef, Point<Pixels>)>);

impl Global for Open {}

/// The open popover's link on GitHub, by flow file: resolved once when it
/// opens, off the UI thread (it asks git three times), not on each redraw.
#[derive(Default)]
struct Link(Option<(std::path::PathBuf, Option<String>)>);

impl Global for Link {}

fn resolve_link(path: std::path::PathBuf, cx: &mut App) {
    cx.set_global(Link::default());
    cx.spawn(async move |cx| {
        let link = cx.background_executor().spawn({
            let path = path.clone();
            async move { github_link(&path) }
        });
        let link = link.await;
        cx.update(|cx| {
            cx.set_global(Link(Some((path, link))));
            cx.refresh_windows();
        });
    })
    .detach();
}

fn close(cx: &mut App) {
    cx.set_global(Open::default());
    cx.refresh_windows();
}

/// Moves a flow between the user's flows and the project's (`root`),
/// keeping its id and the mappings to it. Returns where it is now.
pub fn move_flow(at: &FlowRef, root: &Path, window: &mut Window, cx: &mut App) -> Option<FlowRef> {
    let dir = dove_agents::native::agent_dir()?;
    let store = FlowStore::open(&dir);
    let index = store.index();
    // Mappings to the old place go to the new one.
    let remap = |from: &FlowId, to: &FlowId| -> std::io::Result<()> {
        for (key, id) in &index.projects {
            if id == from {
                store.set_project(key, Some(to))?;
            }
        }
        if index.default.as_ref() == Some(from) {
            store.set_default(Some(to))?;
        }
        Ok(())
    };
    let moved = (|| -> Result<(FlowRef, String), String> {
        match at {
            FlowRef::User(id) => {
                let flow = store.load(id).map_err(|error| error.to_string())?;
                let path = project::adopt(root, &flow).map_err(|error| error.to_string())?;
                let to = project::reference(&path);
                remap(id, &to).map_err(|error| error.to_string())?;
                store.delete(id).map_err(|error| error.to_string())?;
                Ok((FlowRef::Project(path), format!("{} is in .dove/flows now: commit it to share it.", flow.name)))
            }
            FlowRef::Project(path) => {
                let mut flow: Flow = project::read(path).map_err(|error| error.to_string())?;
                let from = project::reference(path);
                let flow = if store.path(&flow.id).is_some_and(|file| !file.exists()) {
                    store.save(&mut flow).map_err(|error| error.to_string())?;
                    flow
                } else {
                    store.create(flow).map_err(|error| error.to_string())?
                };
                remap(&from, &flow.id).map_err(|error| error.to_string())?;
                project::delete(path).map_err(|error| error.to_string())?;
                Ok((FlowRef::User(flow.id.clone()), format!("{} is saved on this computer only now.", flow.name)))
            }
            FlowRef::Builtin => Err(format!("{} can't move", BUILTIN_ID)),
        }
    })();
    match moved {
        Ok((now, said)) => {
            crate::flow_triggers::FlowLibrary::refresh_global(cx);
            notify(window, cx, NoticeLevel::Info, said);
            Some(now)
        }
        Err(error) => {
            notify(window, cx, NoticeLevel::Error, format!("The flow couldn't move: {error}"));
            None
        }
    }
}

/// The flow at `at`, read now.
fn load(at: &FlowRef) -> Option<Flow> {
    match at {
        FlowRef::User(id) => FlowStore::open(&dove_agents::native::agent_dir()?).load(id).ok(),
        FlowRef::Project(path) => project::read(path).ok(),
        FlowRef::Builtin => None,
    }
}

/// The flow file's page on GitHub, on the current branch.
fn github_link(path: &Path) -> Option<String> {
    let root = git::toplevel(path)?;
    let page = git::github_page(&root)?;
    let branch = git::branch(&root).unwrap_or_else(|| "main".into());
    Some(format!("{page}/blob/{branch}/{}", git::relative(&root, path)))
}

fn project_root(cx: &App) -> Option<std::path::PathBuf> {
    let deps = cx.try_global::<crate::panes::PaneDeps>()?;
    let project = deps.project.read(cx);
    (!project.is_none()).then(|| project.root().to_path_buf())
}

/// The editor's Share button for the flow at `at`, with its popover.
/// `on_moved` runs after the flow moved between the user's flows and the
/// project's.
pub fn share_button(at: FlowRef, on_moved: OnMoved, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let open = cx.try_global::<Open>().and_then(|open| open.0.clone()).filter(|(open, _)| *open == at);
    let clicked = at.clone();
    div()
        .child(
            div()
                .id("flow-share")
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(23.))
                .px(px(9.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .child(Icon::new(IconName::ExternalLink).size(px(13.)).text_color(t.text))
                .child(div().text_size(px(12.)).text_color(t.text).child("Share"))
                .on_click(move |event, _, cx| {
                    let shown = cx.try_global::<Open>().is_some_and(|open| open.0.as_ref().is_some_and(|(open, _)| *open == clicked));
                    if shown {
                        close(cx);
                    } else {
                        let at = event.position();
                        cx.set_global(Open(Some((clicked.clone(), point(at.x + px(30.), at.y + px(16.))))));
                        if let FlowRef::Project(path) = &clicked {
                            resolve_link(path.clone(), cx);
                        }
                        cx.refresh_windows();
                    }
                }),
        )
        .when_some(open, |this, (at, position)| {
            this.child(
                deferred(
                    anchored()
                        .position(position)
                        .anchor(Anchor::TopRight)
                        .snap_to_window_with_margin(px(8.))
                        .child(popover(at, on_moved, cx)),
                )
                .with_priority(2),
            )
        })
        .into_any_element()
}

fn popover(at: FlowRef, on_moved: OnMoved, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let flow = load(&at);
    let name = flow.as_ref().map_or_else(|| "the flow".to_owned(), |flow| flow.name.clone());
    let root = project_root(cx);
    let in_project = matches!(at, FlowRef::Project(_));
    let place = |id: &'static str, title: &'static str, detail: String, on: bool| {
        div()
            .id(id)
            .flex()
            .items_start()
            .gap(px(9.))
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .map(|this| {
                if on {
                    this.border(px(1.5)).border_color(t.blue).bg(with_alpha(t.blue, 0x0f))
                } else {
                    this.border_1().border_color(t.border_subtle).cursor_pointer().hover(|this| this.bg(t.surface_hover))
                }
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .mt(px(2.))
                    .size(px(14.))
                    .rounded(px(7.))
                    .border(px(1.5))
                    .border_color(if on { t.blue } else { t.text_faint })
                    .when(on, |this| this.child(div().size(px(6.)).rounded(px(3.)).bg(t.blue))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(title))
                    .child(div().text_size(px(11.)).line_height(px(15.)).text_color(t.text_muted).child(detail)),
            )
    };
    let action = |id: &'static str, icon: IconName, label: &'static str, hint: &'static str, enabled: bool| {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .px(px(6.))
            .rounded(px(6.))
            .when(enabled, |this| this.cursor_pointer().hover(|this| this.bg(t.surface_hover)))
            .when(!enabled, |this| this.opacity(0.5))
            .child(Icon::new(icon).size(px(13.)).text_color(t.text_secondary))
            .child(div().flex_1().text_size(px(12.5)).text_color(t.text).child(label))
            .child(div().text_size(px(11.)).text_color(t.text_muted).child(hint))
    };
    let mover = {
        let (at, root, on_moved) = (at.clone(), root.clone(), on_moved.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            close(cx);
            let Some(root) = root.clone() else { return };
            if let Some(now) = move_flow(&at, &root, window, cx) {
                on_moved(now, window, cx);
            }
        }
    };
    let export = flow.clone();
    let text = flow.as_ref().map(dove_flow::to_json);
    let link = match &at {
        FlowRef::Project(path) => {
            cx.try_global::<Link>().and_then(|link| link.0.as_ref()).filter(|(at, _)| at == path).and_then(|(_, link)| link.clone())
        }
        _ => None,
    };
    div()
        .id("flow-share-popover")
        .occlude()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w(px(360.))
        .p(px(10.))
        .rounded(px(10.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
        .on_mouse_down_out(|_, _, cx| close(cx))
        .child(
            div()
                .px(px(2.))
                .pb(px(2.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(format!("Where {name} lives")),
        )
        .child(
            place("share-me", "Just me", "Saved on this computer only".to_owned(), !in_project)
                .when(in_project, |this| this.on_click(mover.clone())),
        )
        .when_some(root.clone(), |this, root| {
            let project = root.file_name().map_or_else(|| "the project".to_owned(), |name| name.to_string_lossy().into_owned());
            this.child(
                place(
                    "share-project",
                    "This project",
                    format!("In .dove/flows. Anyone who clones {project} gets it through git."),
                    in_project,
                )
                .when(!in_project, |this| this.on_click(mover.clone())),
            )
        })
        .child(div().my(px(2.)).h(px(1.)).bg(t.surface_subtle))
        .child(action("share-export", IconName::ArrowDown, "Export as a file…", ".json", export.is_some()).on_click(move |_, _, cx| {
            close(cx);
            if let Some(flow) = export.clone() {
                FlowsPage::export(std::sync::Arc::new(flow), cx);
            }
        }))
        .child(action("share-copy", IconName::Copy, "Copy as text", "paste into any chat or issue", text.is_some()).on_click(
            move |_, window, cx| {
                close(cx);
                if let Some(text) = text.clone() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    notify(window, cx, NoticeLevel::Info, "Copied the flow as text.");
                }
            },
        ))
        .child(action("share-github", IconName::Github, "Copy its link on GitHub", "after you push", link.is_some()).on_click(
            move |_, window, cx| {
                close(cx);
                if let Some(link) = link.clone() {
                    cx.write_to_clipboard(ClipboardItem::new_string(link));
                    notify(window, cx, NoticeLevel::Info, "Copied its GitHub link. It opens once you push.");
                }
            },
        ))
        .into_any_element()
}
