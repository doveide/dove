//! The lightbulb beside a problem ("Editor · more interactions", Quick
//! fix): a 20×18 yellow chip over the line number of the cursor's line when
//! that line has a problem; it opens the quick-fix menu. And "Wait for
//! Worker": the problem left to the agent working on the file, its bulb
//! hidden until the agent stops; if the problem is still there then, a
//! notice says so.

use dove_build::Severity;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, input::RopeExt as _};
use gpui_kit::*;

use super::FilePanel;
use crate::{
    chrome::quick_fix::WorkingAgent,
    panes::problems,
    project::NoticeLevel,
    tasks,
    theme::{tokens, with_alpha},
    workspace::notify,
};

/// A problem left to an agent (Wait for Worker).
pub(super) struct Waiting {
    agent: WorkingAgent,
    /// 0-based.
    line: usize,
    message: SharedString,
}

impl FilePanel {
    /// The agent working on this file right now, with what it is doing.
    pub(super) fn working_agent(&self, cx: &mut App) -> Option<WorkingAgent> {
        for in_file in tasks::agents_in_file(&self.path, cx) {
            let summary = tasks::summarize(&in_file.session, cx);
            if let Some(line) = summary.agents.into_iter().find(|line| line.name == in_file.agent && line.working) {
                let activity = Some(line.activity).filter(|activity| !activity.is_empty());
                return Some(WorkingAgent { role: in_file.role, agent: in_file.agent.clone(), activity });
            }
        }
        None
    }

    /// Wait for `agent` about the problem on 0-based `line`.
    pub(super) fn wait_for(&mut self, agent: WorkingAgent, line: usize, message: SharedString, cx: &mut Context<Self>) {
        self.waiting = Some(Waiting { agent, line, message });
        cx.notify();
    }

    /// Once the agent waited for has stopped: say whether its problem is
    /// still there.
    pub(super) fn check_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(waiting) = &self.waiting else { return };
        let still_working = self.working_agent(cx).is_some_and(|agent| agent.agent == waiting.agent.agent);
        if still_working {
            return;
        }
        let Some(waiting) = self.waiting.take() else { return };
        let left = problem_lines(&self.path, cx).iter().any(|(line, _)| *line == waiting.line);
        if left {
            let text = format!(
                "{} stopped, and line {} still has: {}",
                waiting.agent.role.label(),
                waiting.line + 1,
                waiting.message
            );
            notify(window, cx, NoticeLevel::Info, text);
        }
        cx.notify();
    }

    /// The bulb over the cursor's line number when the line has a problem;
    /// it stays while its quick-fix menu is open (16802).
    pub(super) fn render_lightbulb(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.load_error.is_some() || self.rendered {
            return None;
        }
        let editor = self.editor.read(cx);
        // Mid-word with completions open (14378), the line's problem is the
        // unfinished word: no bulb until the typing settles.
        if editor.completion_menu_state().open {
            return None;
        }
        let row = editor.cursor_position().line as usize;
        if !editor.visible_row_range().is_some_and(|rows| rows.contains(&row)) {
            return None;
        }
        if self.waiting.as_ref().is_some_and(|waiting| waiting.line == row) {
            return None;
        }
        let start = editor.text().line_start_offset(row);
        let line = editor.range_to_bounds(&(start..start))?;
        if !problem_lines(&self.path, cx).iter().any(|(line, severity)| *line == row && severity_shows(*severity)) {
            return None;
        }
        let pane = self.bounds.get();
        let t = tokens(cx);
        let top = line.top() - pane.top() + (line.size.height - px(18.)) / 2.;
        Some(
            div()
                .id("lightbulb")
                .absolute()
                .left(px(2.))
                .top(top)
                .w(px(20.))
                .h(px(18.))
                .rounded(px(4.))
                .bg(with_alpha(t.yellow, 0x2e))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(Icon::new(IconName::Lightbulb).size(px(14.)).text_color(t.yellow))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_quick_fix(window, cx)))
                .into_any_element(),
        )
    }
}

/// Errors and warnings get a bulb; notes and hints do not.
fn severity_shows(severity: Severity) -> bool {
    matches!(severity, Severity::Error | Severity::Warning)
}

/// The 0-based lines of `path`'s problems, with their severity.
fn problem_lines(path: &std::path::Path, cx: &mut App) -> Vec<(usize, Severity)> {
    let store = problems::store(cx);
    let store = store.read(cx);
    store
        .file(path)
        .map(|file| {
            file.problems
                .iter()
                .filter(|problem| problem.diagnostic.line > 0)
                .map(|problem| (problem.diagnostic.line as usize - 1, problem.diagnostic.severity))
                .collect()
        })
        .unwrap_or_default()
}
