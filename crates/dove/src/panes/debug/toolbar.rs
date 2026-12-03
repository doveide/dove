//! The debug toolbar: a glass bar floating over the top of the file pane
//! the program stopped in, with where it is ("Paused breakpoint · g18")
//! and Continue (or Pause), Step over, Step into, Step out, Restart, Stop.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    PauseDebugging, RestartDebugging, StartDebugging, StepInto, StepOut, StepOver, StopDebugging,
    store::{DebugStore, Phase, Status},
};
use crate::{
    theme::{Tokens, tokens},
    workspace::Workspace,
};

/// Where the toolbar's top sits in a file pane: under the breadcrumb.
const TOP: f32 = 37.;

/// The toolbar for the file pane `pane` showing `path`, positioned over its
/// top, when that pane hosts it: the program stopped in its file, or (before
/// the first stop) it is the file in front.
pub fn for_file_pane(path: &std::path::Path, pane: EntityId, workspace: &WeakEntity<Workspace>, cx: &App) -> Option<AnyElement> {
    let store = super::store::read(cx)?;
    let hosts = match store.toolbar_path() {
        Some(host) => super::model::path_key(host) == super::model::path_key(path),
        None => workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).active_file())
            .is_some_and(|file| file.entity_id() == pane),
    };
    if !hosts {
        return None;
    }
    let bar = toolbar(store, &tokens(cx))?;
    Some(
        div()
            .absolute()
            .top(px(TOP))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(bar)
            .into_any_element(),
    )
}

const WIDTH: f32 = 420.;
const HEIGHT: f32 = 44.;
const BUTTON: f32 = 32.;

/// The toolbar for the store's session, or `None` when nothing runs.
pub fn toolbar(store: &DebugStore, t: &Tokens) -> Option<AnyElement> {
    let (dot, label, detail, paused) = match store.phase() {
        Phase::Live(live) => match &live.status {
            Status::Paused { reason, text } => {
                let mut detail = reason.to_string();
                if let Some(text) = text.as_ref().filter(|_| reason.as_ref() == "exception") {
                    detail = format!("{detail}: {text}");
                }
                if let Some(thread) = live.thread_short() {
                    detail = format!("{detail} · {thread}");
                }
                (t.warning, "Paused", detail, true)
            }
            Status::Running => (t.status_done, "Running", live.config.name.clone(), false),
        },
        Phase::Starting { config } => (t.accent, "Starting", config.name.clone(), false),
        Phase::Building { config, .. } => (t.accent, "Building", config.name.clone(), false),
        _ => return None,
    };
    let live = matches!(store.phase(), Phase::Live(_));
    let button = |id: &'static str, icon: IconName, color: Hsla, tip: &'static str, enabled: bool, action: Box<dyn Action>| {
        div()
            .id(id)
            .flex_none()
            .size(px(BUTTON))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(9.))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(t.hover_bg))
                    .active(|style| style.opacity(0.8))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        window.dispatch_action(action.boxed_clone(), cx)
                    })
            })
            .when(!enabled, |this| this.opacity(0.4))
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .child(Icon::new(icon).size(px(16.)).text_color(color))
    };
    let continue_or_pause = if paused || !live {
        button(
            "dbg-continue",
            IconName::Play,
            t.status_done,
            "Continue (F5)",
            paused,
            Box::new(StartDebugging),
        )
    } else {
        button(
            "dbg-pause",
            IconName::Pause,
            t.text_secondary,
            "Pause (F6)",
            true,
            Box::new(PauseDebugging),
        )
    };
    Some(
        h_flex()
            .id("debug-toolbar")
            .occlude()
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .pl(px(14.))
            .pr(px(8.))
            .gap(px(2.))
            .rounded(px(14.))
            .backdrop_blur(px(12.))
            .bg(t.glass_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![BoxShadow {
                color: t.shadow,
                offset: point(px(0.), px(8.)),
                blur_radius: px(20.),
                spread_radius: px(0.),
                inset: false,
            }])
            .font_family(t.ui_font.clone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().flex_none().size(px(8.)).rounded_full().bg(dot))
            .child(div().flex_none().w(px(6.)))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(label),
            )
            .child(
                div()
                    .min_w_0()
                    .ml(px(4.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(detail),
            )
            .child(div().flex_1())
            .child(continue_or_pause)
            .child(button(
                "dbg-over",
                IconName::Redo2,
                t.text_secondary,
                "Step over (F10)",
                paused,
                Box::new(StepOver),
            ))
            .child(button(
                "dbg-into",
                IconName::ArrowDownToLine,
                t.text_secondary,
                "Step into (F11)",
                paused,
                Box::new(StepInto),
            ))
            .child(button(
                "dbg-out",
                IconName::ArrowUpFromLine,
                t.text_secondary,
                "Step out (Shift+F11)",
                paused,
                Box::new(StepOut),
            ))
            .child(button(
                "dbg-restart",
                IconName::RotateCcw,
                t.text_secondary,
                concat!("Restart (", crate::actions::secondary_name!(), "+Shift+F5)"),
                live,
                Box::new(RestartDebugging),
            ))
            .child(button(
                "dbg-stop",
                IconName::Square,
                t.danger,
                "Stop (Shift+F5)",
                true,
                Box::new(StopDebugging),
            ))
            .into_any_element(),
    )
}
