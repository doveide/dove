//! The bar a file pane shows under its breadcrumb when the file's language
//! server isn't installed: "JSON support needs vscode-json-language-server"
//! with Install, "Don't ask for JSON" and a close button. Installing shows
//! what it is doing and how far along, with Cancel; a failure says why,
//! with Retry. When dove can't install the server (it is built with Go,
//! which isn't there) the bar says so and links to where to get it.
//!
//! Nothing here moves at rest: the progress line only changes when the
//! install reports progress.

use std::{cell::RefCell, collections::BTreeMap};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
#[cfg(automation)]
use serde_json::{Value, json};

use crate::{
    lsp::{
        MissingServer,
        installs::{self, Job},
    },
    theme::{Tokens, tokens},
};

const HEIGHT: f32 = 34.;
const ICON: f32 = 14.;
const PROGRESS_HEIGHT: f32 = 2.;

thread_local! {
    /// What each pane's bar says and where its buttons are, by pane, for
    /// the automation's `state`.
    static DRAWN: RefCell<BTreeMap<u64, Drawn>> = const { RefCell::new(BTreeMap::new()) };
}

struct Drawn {
    #[cfg(automation)]
    text: String,
    buttons: Vec<(&'static str, Bounds<Pixels>)>,
}

/// The bar for `missing`, or `None` when it shouldn't show (closed, or the
/// user said not to ask). `id` keeps its elements apart from other panes'.
pub fn render(missing: &MissingServer, id: EntityId, cx: &mut App) -> Option<AnyElement> {
    forget(id);
    let installs = installs::installs(cx);
    let state = installs.read(cx);
    let folder = installs::folder(missing.server).to_owned();
    let job = state.job(&folder);
    if job.is_none() && !state.asks(missing.language) {
        return None;
    }
    let t = tokens(cx);
    let language = missing.language.name.as_str();
    let server = missing.server.id.as_str();

    let bar = match job {
        Some(Job::Running { verb, progress, .. }) => {
            let text = format!("{verb} {server} · {}", progress.message);
            let fraction = progress.fraction;
            row(id, IconName::Download, t.accent, text, None, &t)
                .child(button(id, "Cancel", false, &t, {
                    let folder = folder.clone();
                    move |_, cx| installs::installs(cx).update(cx, |installs, cx| installs.cancel(&folder, cx))
                }))
                .when_some(fraction, |bar, fraction| bar.child(progress_line(fraction, &t)))
        }
        Some(Job::Failed { verb, reason }) => {
            let first = reason.lines().next().unwrap_or_default();
            let what = match *verb {
                "Removing" => "remove",
                "Updating" => "update",
                _ => "install",
            };
            let text = format!("Couldn't {what} {server}: {first}");
            let target = missing.server;
            row(id, IconName::CircleAlert, t.danger, text, None, &t)
                .child(button(id, "Retry", true, &t, move |_, cx| {
                    installs::installs(cx).update(cx, |installs, cx| installs.install(target, cx))
                }))
                .child(close(id, &t, {
                    let folder = folder.clone();
                    let language = missing.language;
                    move |_, cx| {
                        installs::installs(cx).update(cx, |installs, cx| {
                            installs.clear(&folder, cx);
                            installs.dismiss(language, cx);
                        })
                    }
                }))
        }
        None => {
            let language_ref = missing.language;
            let (detail, action): (Option<String>, Option<AnyElement>) = match &missing.offer {
                Ok(plan) => {
                    let target = missing.server;
                    let detail = if plan.installs_node() {
                        Some("installs Node.js too, into dove's folder".to_owned())
                    } else {
                        plan.emulated().then(|| dove_lsp::install::EMULATED.to_owned())
                    };
                    let install = button(id, "Install", true, &t, move |_, cx| {
                        installs::installs(cx).update(cx, |installs, cx| installs.install(target, cx))
                    });
                    (detail, Some(install.into_any_element()))
                }
                Err(dove_lsp::install::Blocked::Needs(toolchain)) => {
                    let (name, url) = (toolchain.name(), toolchain.url());
                    let get = button(id, "Get it", false, &t, move |_, cx| cx.open_url(url));
                    (Some(format!("which needs {name}, not installed")), Some(get.into_any_element()))
                }
                Err(blocked) => (Some(blocked.to_string()), None),
            };
            let text = format!("{language} support needs {server}");
            row(id, IconName::PackagePlus, t.text_secondary, text, detail, &t)
                .children(action)
                .child(link(id, format!("Don't ask for {language}"), &t, move |_, cx| {
                    installs::installs(cx).update(cx, |installs, cx| installs.never_ask(language_ref, cx))
                }))
                .child(close(id, &t, move |_, cx| installs::installs(cx).update(cx, |installs, cx| installs.dismiss(language_ref, cx))))
        }
    };
    Some(bar.into_any_element())
}

/// The bar's frame: an icon, the message and its muted detail; the caller
/// adds the buttons.
fn row(id: EntityId, icon: IconName, tint: Hsla, text: String, detail: Option<String>, t: &Tokens) -> Div {
    DRAWN.with(|drawn| {
        drawn.borrow_mut().insert(
            id.as_u64(),
            Drawn {
                #[cfg(automation)]
                text: text.clone(),
                buttons: Vec::new(),
            },
        )
    });
    h_flex()
        .relative()
        .flex_none()
        .h(px(HEIGHT))
        .mx(px(8.))
        .mb(px(4.))
        .px(px(12.))
        .gap(px(10.))
        .rounded(t.radius_control)
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border)
        .overflow_hidden()
        .text_size(t.row_size)
        .child(Icon::new(icon).flex_none().size(px(ICON)).text_color(tint))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .child(div().flex_none().max_w_full().truncate().text_color(t.text).child(text))
                .when_some(detail, |line, detail| {
                    line.child(div().min_w_0().truncate().text_color(t.text_muted).child(format!("· {detail}")))
                }),
        )
}

/// How far the install is, along the bar's bottom edge.
fn progress_line(fraction: f32, t: &Tokens) -> Div {
    div().absolute().left_0().bottom_0().h(px(PROGRESS_HEIGHT)).w(relative(fraction.clamp(0., 1.))).bg(t.accent)
}

/// A button whose place is recorded for the automation.
fn button(
    id: EntityId,
    label: &'static str,
    primary: bool,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = if primary { t.accent.opacity(0.88) } else { t.hover_bg };
    h_flex()
        .id(ElementId::NamedInteger(format!("server-bar-{label}").into(), id.as_u64()))
        .relative()
        .flex_none()
        .h(px(24.))
        .px(px(10.))
        .rounded(px(6.))
        .cursor_pointer()
        .map(|button| {
            if primary {
                button.bg(t.accent).text_color(t.on_primary).font_weight(FontWeight::SEMIBOLD)
            } else {
                button.bg(t.panel_bg).border_1().border_color(t.border_strong).text_color(t.text)
            }
        })
        .hover(move |style| style.bg(hover))
        .child(label)
        .child(recorder(id, label))
        .on_click(move |event, _, cx| on_click(event, cx))
}

/// A quiet text button.
fn link(id: EntityId, label: String, t: &Tokens, on_click: impl Fn(&ClickEvent, &mut App) + 'static) -> Stateful<Div> {
    let hover = t.text;
    div()
        .id(ElementId::NamedInteger("server-bar-never".into(), id.as_u64()))
        .relative()
        .flex_none()
        .cursor_pointer()
        .text_color(t.text_muted)
        .hover(move |style| style.text_color(hover))
        .child(label)
        .child(recorder(id, "Don't ask"))
        .on_click(move |event, _, cx| on_click(event, cx))
}

/// The close button.
fn close(id: EntityId, t: &Tokens, on_click: impl Fn(&ClickEvent, &mut App) + 'static) -> Stateful<Div> {
    let hover = t.hover_bg;
    h_flex()
        .id(ElementId::NamedInteger("server-bar-close".into(), id.as_u64()))
        .relative()
        .flex_none()
        .size(px(22.))
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted))
        .child(recorder(id, "Close"))
        .on_click(move |event, _, cx| on_click(event, cx))
}

/// Remember where `label`'s button in `id`'s bar was drawn.
fn recorder(id: EntityId, label: &'static str) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            DRAWN.with(|drawn| {
                if let Some(drawn) = drawn.borrow_mut().get_mut(&id.as_u64()) {
                    drawn.buttons.retain(|(known, _)| *known != label);
                    drawn.buttons.push((label, bounds));
                }
            })
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// `id`'s pane shows no bar (any more).
pub fn forget(id: EntityId) {
    DRAWN.with(|drawn| drawn.borrow_mut().remove(&id.as_u64()));
}

/// The bars shown, each its message and buttons with their bounds, for
/// the automation's `state`.
#[cfg(automation)]
pub fn automation_state() -> Value {
    DRAWN.with(|drawn| {
        drawn
            .borrow()
            .values()
            .map(|drawn| {
                json!({
                    "text": drawn.text,
                    "buttons": drawn.buttons.iter().map(|(label, bounds)| json!({
                        "label": label,
                        "x": f32::from(bounds.origin.x),
                        "y": f32::from(bounds.origin.y),
                        "width": f32::from(bounds.size.width),
                        "height": f32::from(bounds.size.height),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect()
    })
}
