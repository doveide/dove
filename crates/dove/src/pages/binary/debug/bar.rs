//! The paused bar (frame C3's "debug bar", in the breadcrumb's place) and
//! state 09's banner when no debug target can start the program.

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::model::{Debugger, Phase};
use crate::{
    ai::binary::DebugTarget,
    binary::session::BinarySession,
    kit::Control as _,
    pages::binary::{document::ContextBar, documents},
    theme::{Tokens, tokens, with_alpha},
};

/// Show the debugger's bar on each of its binary's documents (or take it
/// away), leaving other features' bars alone.
pub fn show(debugger: &Entity<Debugger>, session: &Entity<BinarySession>, cx: &mut App) {
    let (key, phase, live) = {
        let debugger = debugger.read(cx);
        (debugger.key(), debugger.phase().clone(), debugger.is_live())
    };
    for panel in documents(session, cx) {
        if panel.read(cx).id(cx).binary != key {
            continue;
        }
        let ours = panel.read(cx).bar().is_some_and(|bar| {
            let kind = bar.view.entity_type();
            kind == std::any::TypeId::of::<PausedBar>() || kind == std::any::TypeId::of::<NoTargetBar>()
        });
        let bar = if live {
            let debugger = debugger.clone();
            Some(ContextBar { view: cx.new(|cx| PausedBar::new(debugger, cx)).into(), replaces_breadcrumb: true })
        } else if phase == Phase::NoTarget {
            let debugger = debugger.clone();
            Some(ContextBar { view: cx.new(|cx| NoTargetBar::new(debugger, cx)).into(), replaces_breadcrumb: false })
        } else {
            None
        };
        if bar.is_some() || ours {
            panel.update(cx, |panel, cx| panel.set_bar(bar, cx));
        }
    }
}

/// "· tar -tf sample.tar · in WSL through gdbserver": the program's words
/// as the target runs it, where it runs and the debug server.
pub fn describe(target: &DebugTarget, program: &str) -> String {
    let runs = target.runs(program);
    format!("· {} · {} through {}", runs.line, runs.host, runs.server)
}

/// What the bar says first.
fn headline(debugger: &Debugger) -> SharedString {
    match debugger.phase() {
        Phase::Starting => "Starting".into(),
        Phase::Running => "Running".into(),
        Phase::Paused => {
            if let Some(number) = debugger.hit_breakpoint() {
                return format!("Paused at breakpoint {number}").into();
            }
            match debugger.stop_info().and_then(|stop| stop.reason.clone()) {
                Some(dove_binary::wire::debug::StopReason::Step) => "Paused after a step".into(),
                Some(dove_binary::wire::debug::StopReason::Initial) => "Paused before it started".into(),
                Some(dove_binary::wire::debug::StopReason::Interrupted) => "Paused".into(),
                Some(dove_binary::wire::debug::StopReason::Watchpoint) => "Paused at a watchpoint".into(),
                Some(dove_binary::wire::debug::StopReason::Signal) => match debugger.stop_info().and_then(|stop| stop.signal) {
                    Some(signal) => format!("Paused by signal {signal}").into(),
                    None => "Paused by a signal".into(),
                },
                _ => "Paused".into(),
            }
        }
        Phase::Ended(Some(code)) => format!("Exited with code {code}").into(),
        Phase::Ended(None) => "The program ended".into(),
        Phase::Failed(message) => message.clone(),
        Phase::Idle | Phase::NoTarget => SharedString::default(),
    }
}

/// The paused bar: a dot, what happened, how the program runs, and
/// Continue, Step over, Step into and Stop.
pub struct PausedBar {
    debugger: Entity<Debugger>,
    _subscription: Subscription,
}

impl PausedBar {
    fn new(debugger: Entity<Debugger>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&debugger, |_, _, cx| cx.notify());
        Self { debugger, _subscription: subscription }
    }
}

/// One of the bar's buttons: 13px icon, 12px label, 3/8/3/7 padding.
fn bar_button(
    id: &'static str,
    icon: IconName,
    icon_size: f32,
    icon_color: Hsla,
    label: &'static str,
    filled: bool,
    enabled: bool,
    t: &Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = t.veil(0x14);
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(5.))
        .pt(px(3.))
        .pb(px(3.))
        .pl(px(7.))
        .pr(px(8.))
        .rounded(px(6.))
        .when(filled, |this| this.bg(t.veil(0x14)))
        .text_size(px(12.))
        .text_color(t.text)
        .child(h_flex().size(px(13.)).flex_none().justify_center().child(Icon::new(icon).size(px(icon_size)).text_color(icon_color)))
        .child(label)
        .when(!enabled, |this| this.opacity(0.4))
        .when(enabled, |this| {
            this.control(accesskit::Role::Button, label, t).cursor_pointer().hover(move |this| this.bg(hover)).on_click(
                move |_, window, cx| {
                    cx.stop_propagation();
                    on_click(window, cx);
                },
            )
        })
}

impl Render for PausedBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let debugger = self.debugger.read(cx);
        let phase = debugger.phase().clone();
        let paused = phase == Phase::Paused && !debugger.is_busy();
        let dot = match &phase {
            Phase::Paused | Phase::Starting => t.warning,
            Phase::Running => t.status_done,
            Phase::Failed(_) => t.danger,
            _ => t.text_faint,
        };
        let detail = debugger.target().map(|target| describe(target, &debugger.program_name(cx)));
        let headline = headline(debugger);
        let (cont, over, into, stop) = (self.debugger.clone(), self.debugger.clone(), self.debugger.clone(), self.debugger.clone());
        h_flex()
            .id("binary-debug-bar")
            .flex_none()
            .w_full()
            .h(px(36.))
            .gap(px(6.))
            .pl(px(14.))
            .pr(px(12.))
            .bg(with_alpha(t.warning, 0x12))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(div().flex_none().size(px(7.)).rounded_full().bg(dot))
            .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(headline))
            .children(detail.map(|detail| div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(detail)))
            .child(div().flex_1())
            .child(bar_button("binary-debug-continue", IconName::Play, 11., t.text, "Continue", true, paused, &t, move |window, cx| {
                cont.update(cx, |debugger, cx| debugger.start_or_continue(window, cx))
            }))
            .child(bar_button("binary-debug-step-over", IconName::Redo2, 11., t.text, "Step over", false, paused, &t, move |_, cx| {
                over.update(cx, |debugger, cx| debugger.step_over(cx))
            }))
            .child(bar_button(
                "binary-debug-step-into",
                IconName::ArrowDownToLine,
                11.,
                t.text,
                "Step into",
                false,
                paused,
                &t,
                move |_, cx| into.update(cx, |debugger, cx| debugger.step_into(cx)),
            ))
            .child(bar_button("binary-debug-stop", IconName::Square, 9.5, t.danger, "Stop", false, true, &t, move |_, cx| {
                stop.update(cx, |debugger, cx| debugger.stop(cx))
            }))
    }
}

/// State 09: nothing can start the program yet.
pub struct NoTargetBar {
    debugger: Entity<Debugger>,
    _subscription: Subscription,
}

impl NoTargetBar {
    fn new(debugger: Entity<Debugger>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&debugger, |_, _, cx| cx.notify());
        Self { debugger, _subscription: subscription }
    }
}

/// "a Linux program", "a Windows program": what the format runs on.
fn kind_of_program(format: Option<&str>) -> &'static str {
    match format.map(str::to_ascii_lowercase).as_deref() {
        Some("pe" | "pe32" | "pe32+" | "coff") => "a Windows program",
        Some("mach-o" | "macho") => "a Mac program",
        Some("elf") => "a Linux program",
        _ => "this program",
    }
}

impl Render for NoTargetBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let debugger = self.debugger.read(cx);
        let name =
            Path::new(debugger.program_name(cx).as_ref()).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        let kind = kind_of_program(debugger.format(cx).as_deref());
        let session = debugger.session().clone();
        let dismiss = self.debugger.clone();
        v_flex()
            .id("binary-debug-no-target")
            .flex_none()
            .w_full()
            .p(px(16.))
            .gap(px(10.))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .p(px(12.))
                    .rounded(px(9.))
                    .bg(with_alpha(t.warning, 0x14))
                    .border_1()
                    .border_color(with_alpha(t.warning, 0x59))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .child(Icon::new(IconName::Bug).size(px(15.)).text_color(t.warning))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(format!("Nothing can start {name} yet")),
                            ),
                    )
                    .child(div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_secondary).child(format!(
                        "Dove only runs programs through a debug target you added, such as {TARGET_EXAMPLES}. None of them can run {kind} here."
                    )))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .pt(px(2.))
                            .child(
                                h_flex()
                                    .id("binary-debug-add-target")
                                    .px(px(9.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .bg(t.primary)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.on_primary)
                                    .control(accesskit::Role::Button, "Add a debug target…", &t)
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(workspace) = session.upgrade().and_then(|session| session.read(cx).workspace().upgrade()) {
                                            workspace.update(cx, |workspace, cx| {
                                                workspace.open_settings_at(
                                                    crate::settings::registry::Page::Binary,
                                                    Some(crate::ai::ids::BINARY_DEBUG_TARGETS),
                                                    window,
                                                    cx,
                                                )
                                            });
                                        }
                                    })
                                    .child("Add a debug target…"),
                            )
                            .child(
                                h_flex()
                                    .id("binary-debug-not-now")
                                    .px(px(9.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(t.veil(0x24))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .control(accesskit::Role::Button, "Not now", &t)
                                    .cursor_pointer()
                                    .hover(|this| this.bg(t.veil(0x0d)))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        dismiss.update(cx, |debugger, cx| debugger.dismiss(cx));
                                    })
                                    .child("Not now"),
                            ),
                    ),
            )
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Reading, searching and the emulator still work without one."))
    }
}

/// The debug targets state 09 suggests: ones this computer can start
/// (Settings' examples).
const TARGET_EXAMPLES: &str = if cfg!(windows) {
    "WSL with gdbserver or QEMU"
} else if cfg!(target_os = "macos") {
    "gdbserver over SSH or QEMU"
} else {
    "gdbserver or QEMU"
};

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn target(name: &str, program: &str, arguments: &str) -> DebugTarget {
        DebugTarget { name: name.into(), program: program.into(), arguments: crate::ai::binary::split_arguments(arguments) }
    }

    #[test]
    fn the_bar_says_how_the_program_runs() {
        let wsl = target("WSL · gdbserver", "wsl", "gdbserver - /usr/bin/tar -tf sample.tar");
        assert_eq!(describe(&wsl, "tar"), "· tar -tf sample.tar · in WSL through gdbserver");
        let qemu = target("QEMU", "/usr/bin/qemu-aarch64", "-g /tmp/q.sock /srv/fw/init");
        assert_eq!(describe(&qemu, "init"), "· init · in QEMU through its gdbstub");
        // A Mac's target (Settings' example there): another computer's gdbserver.
        let ssh = target("SSH · gdbserver", "/usr/bin/ssh", "linux-box gdbserver - /usr/bin/tar -tf sample.tar");
        assert_eq!(describe(&ssh, "tar"), "· tar -tf sample.tar · over SSH through gdbserver");
        let here = target("lldb-server", r"C:\Program Files\nodejs\node.exe", r"C:\t\bridge.js C:\t\tarcheck.exe C:\t\sample.tar");
        assert_eq!(describe(&here, "tarcheck.exe"), "· tarcheck.exe sample.tar · on this computer through lldb-server");
        // The program not named in the command: its own name.
        assert_eq!(describe(&target("Board", "/opt/probe", ""), "fw.elf"), "· fw.elf · on this computer through Board");
    }

    #[test]
    fn state_09_names_what_kind_of_program_it_is() {
        assert_eq!(kind_of_program(Some("ELF")), "a Linux program");
        assert_eq!(kind_of_program(Some("PE")), "a Windows program");
        assert_eq!(kind_of_program(None), "this program");
    }
}
