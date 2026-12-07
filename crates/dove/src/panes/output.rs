//! The bottom panel's Output tab: what dove's own tools wrote, as text. Two
//! sources, picked at the top: the build (the last build, check, test or
//! run, by you or an agent, as the build runner keeps it) and dove's
//! notices (what dove told you about the project: a branch switched, a pull
//! failed, a server installed). Nothing is kept here; both are read from
//! their stores as they change.

use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent, PanelState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    panes::{PaneDeps, build},
    project::NoticeLevel,
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.output";

/// How many build lines it shows: the build runner keeps more, but the end
/// is what matters here.
const BUILD_LINES: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Build,
    Notices,
}

pub struct OutputPanel {
    deps: PaneDeps,
    source: Source,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl OutputPanel {
    pub fn new(deps: PaneDeps, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let builds = build::builds(cx);
        let subscriptions = vec![
            cx.observe(&builds, |this, _, cx| this.follow(cx)),
            cx.observe(&deps.project, |this, _, cx| this.follow(cx)),
        ];
        Self { deps, source: Source::Build, focus_handle: cx.focus_handle(), scroll: ScrollHandle::new(), _subscriptions: subscriptions }
    }

    /// New output: stay at the end.
    fn follow(&mut self, cx: &mut Context<Self>) {
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    fn pick(&mut self, source: Source, cx: &mut Context<Self>) {
        self.source = source;
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// The lines of the picked source, with whether each reports a failure.
    fn lines(&self, cx: &mut App) -> (Option<SharedString>, Vec<(SharedString, bool)>) {
        match self.source {
            Source::Build => {
                let builds = build::builds(cx);
                let builds = builds.read(cx);
                let Some(run) = builds.run() else {
                    return (None, Vec::new());
                };
                let mut lines = vec![(SharedString::from(format!("$ {}", run.command())), false)];
                lines.extend(run.tail(BUILD_LINES).into_iter().map(|line| {
                    let failed = is_failure(&line);
                    (line, failed)
                }));
                let footer = match (run.outcome(), run.was_stopped()) {
                    (_, true) => Some("Stopped".to_string()),
                    (Some(true), _) => Some(format!("Finished in {:.1} s", run.elapsed_time().as_secs_f32())),
                    (Some(false), _) => Some(format!("Failed after {:.1} s", run.elapsed_time().as_secs_f32())),
                    (None, _) => None,
                };
                let by = if run.by_agent() { " \u{b7} run by an agent" } else { "" };
                (footer.map(|footer| format!("{footer}{by}").into()), lines)
            }
            Source::Notices => {
                let lines = self
                    .deps
                    .project
                    .read(cx)
                    .notices()
                    .iter()
                    .map(|notice| (notice.text.clone(), notice.level == NoticeLevel::Error))
                    .collect();
                (None, lines)
            }
        }
    }
}

/// A build line that reports a failure.
fn is_failure(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("error") || line.contains("FAILED") || line.starts_with("failed") || line.contains(": error")
}

impl EventEmitter<PanelEvent> for OutputPanel {}

impl Focusable for OutputPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for OutputPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for OutputPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Output".into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Output"
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for OutputPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (footer, lines) = self.lines(cx);
        let empty = lines.is_empty();
        let source = self.source;
        let chip = |id: &'static str, label: &'static str, kind: Source, cx: &mut Context<Self>| {
            let selected = source == kind;
            div()
                .id(id)
                .px(px(8.))
                .py(px(2.))
                .rounded(px(6.))
                .text_size(px(12.))
                .cursor_pointer()
                .when(selected, |chip| chip.bg(t.veil(0x17)).text_color(t.text).font_weight(FontWeight::MEDIUM))
                .when(!selected, |chip| chip.text_color(t.text_secondary).hover(|chip| chip.bg(t.veil(0x0a))))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.pick(kind, cx)))
        };
        div()
            .id("dove-output")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(t.panel_bg)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .px(px(12.))
                    .pt(px(8.))
                    .child(chip("dove-output-build", "Build", Source::Build, cx))
                    .child(chip("dove-output-notices", "Dove", Source::Notices, cx))
                    .child(div().flex_1())
                    .children(footer.map(|footer| div().text_size(px(11.5)).text_color(t.text_muted).child(footer))),
            )
            .child(
                div()
                    .id("dove-output-lines")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(16.))
                    .py(px(10.))
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .line_height(px(20.))
                    .when(empty, |this| {
                        this.font_family(t.ui_font.clone()).text_color(t.text_muted).child(match source {
                            Source::Build => "Nothing built yet. Build, check, test and run write here.",
                            Source::Notices => "Nothing from dove yet.",
                        })
                    })
                    .children(lines.into_iter().map(|(line, failed)| {
                        div()
                            .whitespace_nowrap()
                            .text_color(if failed { t.red } else { t.code_text })
                            .child(line)
                    })),
            )
    }
}

pub(crate) fn register(cx: &mut App) {
    gpui_kit::component::dock::register_panel(cx, PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        gpui_kit::component::dock::panel_handle(cx.new(|cx| OutputPanel::new(deps, window, cx)))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn failures_are_told_from_progress() {
        assert!(is_failure("error[E0308]: mismatched types"));
        assert!(is_failure("test gutter::zero_means_off ... FAILED"));
        assert!(!is_failure("    Checking dove-git v0.1.0"));
        assert!(!is_failure("warning: unused variable"));
    }
}
