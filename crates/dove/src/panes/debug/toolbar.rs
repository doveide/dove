//! The debug toolbar: a glass bar floating over the top of the file pane
//! the program stopped in, with where it is ("Paused breakpoint · g18")
//! and Continue (or Pause), Step over, Step into, Step out, Restart, Stop.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::{ManagedTooltipExt as _, Tooltip}};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    PauseDebugging, RestartDebugging, StartDebugging, StepInto, StepOut, StepOver, StopDebugging,
    store::{DebugStore, Phase, Status},
};
use crate::{
    kit::Btn,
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
    let bar = toolbar(store, &tokens(cx), cx)?;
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

/// The toolbar's buttons: an icon, a word and its key (the design's
/// "Continue F5", "Step over F10").
const BUTTON_ICON: f32 = 13.;

/// The toolbar for the store's session, or `None` when nothing runs. While
/// an agent drives it, it says whose it is ("Paused by Tester"), its
/// controls are the agent's (Stop stays yours) and Take over makes it yours.
pub fn toolbar(store: &DebugStore, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let (tone, label, paused) = match store.phase() {
        Phase::Live(live) => match &live.status {
            Status::Paused { .. } => (t.yellow, "Paused", true),
            Status::Running => (t.green, "Running", false),
        },
        Phase::Starting { .. } => (t.text_muted, "Starting", false),
        Phase::Building { .. } => (t.text_muted, "Building", false),
        _ => return None,
    };
    let live = matches!(store.phase(), Phase::Live(_));
    let agent = super::driver::agent(store, cx).filter(|agent| !agent.taken);
    let label: SharedString = match &agent {
        Some(agent) => format!("{label} by {}", agent.name).into(),
        None => label.into(),
    };
    // The agent's session: the controls are its own until you take over.
    let yours = agent.is_none();
    let (paused, live) = (paused && yours, live && yours);
    let button = |id: &'static str,
                  icon: IconName,
                  icon_size: f32,
                  word: &'static str,
                  key: Option<&'static str>,
                  color: Hsla,
                  tip: &'static str,
                  enabled: bool,
                  action: Box<dyn Action>| {
        h_flex()
            .id(id)
            .flex_none()
            .gap(px(5.))
            .py(px(3.))
            .pl(px(7.))
            .pr(px(8.))
            .rounded(px(6.))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(t.veil(0x14)))
                    .active(|style| style.opacity(0.8))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        window.dispatch_action(action.boxed_clone(), cx)
                    })
            })
            .when(!enabled, |this| this.opacity(0.4))
            .managed_tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .child(Icon::new(icon).size(px(icon_size)).text_color(color))
            .child(div().text_size(px(12.)).text_color(color).child(word))
            .children(key.map(|key| {
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(t.text_faint)
                    .child(key)
            }))
    };
    let continue_or_pause = if paused || !live {
        button(
            "dbg-continue",
            IconName::Play,
            15.,
            "Continue",
            Some("F5"),
            t.text,
            "Continue (F5)",
            paused,
            Box::new(StartDebugging),
        )
        .when(paused, |this| this.bg(t.veil(0x1a)))
    } else {
        button("dbg-pause", IconName::Pause, 14., "Pause", Some("F6"), t.text, "Pause (F6)", true, Box::new(PauseDebugging))
    };
    Some(
        h_flex()
            .id("debug-toolbar")
            .occlude()
            .flex_none()
            .p(px(4.))
            .gap(px(2.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .shadow(vec![t.drop_shadow(8., 22., 0x90)])
            .font_family(t.ui_font.clone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .py(px(3.))
                    .px(px(8.))
                    .child(div().flex_none().size(px(7.)).rounded_full().bg(tone))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(tone).child(label)),
            )
            .child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.veil(0x1f)))
            .child(continue_or_pause)
            .child(button(
                "dbg-over",
                IconName::ArrowRight,
                BUTTON_ICON,
                "Step over",
                Some("F10"),
                t.text,
                "Step over (F10)",
                paused,
                Box::new(StepOver),
            ))
            .child(button("dbg-into", IconName::ArrowDown, 12., "Into", Some("F11"), t.text, "Step into (F11)", paused, Box::new(StepInto)))
            .child(button("dbg-out", IconName::ChevronUp, 11., "Out", None, t.text, "Step out (Shift+F11)", paused, Box::new(StepOut)))
            .child(button(
                "dbg-restart",
                IconName::RotateCcw,
                BUTTON_ICON,
                "Restart",
                None,
                t.text,
                concat!("Restart (", crate::actions::secondary_name!(), "+Shift+F5)"),
                live,
                Box::new(RestartDebugging),
            ))
            .child(button("dbg-stop", IconName::Square, BUTTON_ICON, "Stop", None, t.red, "Stop (Shift+F5)", true, Box::new(StopDebugging)))
            .when(!yours, |this| {
                this.child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.veil(0x1f))).child(
                    Btn::new("dbg-take-over", "Take over").small().on_click(|_, _, cx| super::driver::set_taken(true, cx)),
                )
            })
            .into_any_element(),
    )
}
