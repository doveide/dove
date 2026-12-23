//! A shell command (cells "A command, while it runs" and "A command that
//! failed"): "Running  12s ◌" over its `$ cargo test …` line, the last
//! lines of its output live under it, Stop (it alone is killed, the agent
//! goes on) and "Open in Terminal →" (its whole output in a terminal tab,
//! where you can take over); once done, "Ran  cargo check  passed  2.4s",
//! opening to the command and the end of its output. A command that failed
//! shows its exit code ("exit 101  14s") and, without opening, the lines
//! that matter. Under a finished one, Run in terminal types it into a new
//! terminal without running it, and "Show full output →", when its output
//! is longer than what shows, opens all of it read-only in a pane. One that
//! waits for your answer is "Wants to run" over its command.

use std::path::PathBuf;

use dove_agent::{OutputKind, classify_kind};
use dove_agents::{Command, Exit, ItemId, ToolCall, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::{Badge, Body, End, GroupLine, Kind, Object, Step, count, group_end};
use crate::{
    kit::{Btn, SelectableStyledText},
    panes::agents_panel::{chat::From, task_view::TaskView},
    theme::Tokens,
};

/// The output lines an opened command shows.
const TAIL: usize = 12;
/// The live lines under a running command.
const LIVE: usize = 5;
/// The lines of a failed command's output it shows.
const MATTER: usize = 8;
/// The lines kept after a line that matters ("  left: 150").
const AFTER: usize = 3;

pub(super) const ID: &str = "console";

pub(super) struct Console;

impl Kind for Console {
    fn id(&self) -> &'static str {
        ID
    }

    fn claims(&self, call: &ToolCall) -> bool {
        call.kind == ToolKind::Execute && call.title.starts_with("$ ")
    }

    fn timed(&self) -> bool {
        true
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        step.icon = IconName::SquareTerminal;
        match step.end.clone() {
            // The command shows under it, whole.
            End::Running => {
                step.verb = "Running".into();
                step.object = Object::Nothing;
                step.shows_body = true;
            }
            End::NeedsYou => {
                step.verb = "Wants to run".into();
                step.object = Object::Nothing;
                step.shows_body = true;
            }
            // Its exit code, and the lines that matter under it.
            End::Failed(_) => {
                step.verb = "Ran".into();
                step.object = Object::Nothing;
                step.end = End::Failed(ended(call.exit, &call.output).map(SharedString::from));
                step.shows_body = true;
            }
            End::Took(_) => {
                step.verb = "Ran".into();
                step.object = Object::Code(command(call).into());
                step.badge = Some(Badge::pill("passed", super::Tone::Good));
                step.opens = true;
            }
            End::Stopped | End::NeverRan => {
                step.object = Object::Code(command(call).into());
                step.opens = true;
            }
        }
        step
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let t = body.t;
        let focus = body.view.chat_focus_handle();
        let kind = classify_kind(&command_line(call));
        let mut under = v_flex().w_full().pl(px(body.indent)).gap(px(5.)).child(command_block(
            call,
            kind.badge().as_deref(),
            body.at.id("cmd-text"),
            focus.clone(),
            t,
        ));
        match step.end {
            End::NeedsYou => {}
            End::Running => {
                // Its last lines with words in them.
                let mut lines = live(&call.output, LIVE * 4);
                lines.retain(|line| !line.trim().is_empty());
                let lines = lines.split_off(lines.len().saturating_sub(LIVE));
                if !lines.is_empty() {
                    let last = lines.len() - 1;
                    let colored: Vec<(String, Hsla)> = lines
                        .into_iter()
                        .enumerate()
                        .map(|(ix, line)| {
                            let color = line_color(&line, &kind, t, if ix == last { t.text } else { t.text_secondary });
                            let line = if ix == last { format!("{line}\u{258d}") } else { line };
                            (line, color)
                        })
                        .collect();
                    under = under.child(output_block(t).child(selectable_colored_lines(body.at.id("live-out"), &colored, focus)));
                }
                under = under.child(self.actions(call, body, cx));
            }
            End::Failed(_) => {
                let lines = matter(&call.output);
                let cut = printed(&call.output) > lines.len();
                if !lines.is_empty() {
                    let colored: Vec<(String, Hsla)> = lines
                        .into_iter()
                        .map(|(line, bad)| {
                            let color = if bad { t.error_text } else { line_color(&line, &kind, t, t.text_secondary) };
                            (line, color)
                        })
                        .collect();
                    under = under.child(output_block(t).bg(crate::theme::with_alpha(t.red, 0x12)).child(selectable_colored_lines(
                        body.at.id("fail-out"),
                        &colored,
                        focus,
                    )));
                }
                under = under.child(self.finished(call, body, cut, cx));
            }
            End::Took(_) | End::Stopped | End::NeverRan => {
                let mut lines = live(&call.output, TAIL + 1);
                let cut = lines.len() > TAIL;
                if cut {
                    lines.remove(0);
                }
                if !lines.is_empty() {
                    let colored: Vec<(String, Hsla)> = lines
                        .into_iter()
                        .map(|line| {
                            let color = line_color(&line, &kind, t, t.text_muted);
                            (line, color)
                        })
                        .collect();
                    under = under.child(
                        div()
                            .w_full()
                            .px(px(8.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(t.text_muted)
                            .child(selectable_colored_lines(body.at.id("done-out"), &colored, focus)),
                    );
                }
                under = under.child(self.finished(call, body, cut, cx));
            }
        }
        Some(under.into_any_element())
    }

    fn group(&self, _: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        GroupLine {
            icon: IconName::SquareTerminal,
            verb: "Ran".into(),
            object: Object::Note(count(steps.len(), "command", "commands").into()),
            counts: None,
            end: group_end(steps),
        }
    }
}

impl Console {
    /// Stop, and "Open in Terminal →" at the right.
    fn actions(&self, call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Div {
        let (from, item) = (body.at.from, call.id.clone());
        let view = cx.entity().downgrade();
        let stop = {
            let item = item.clone();
            Btn::new(body.at.id("stop"), "Stop").tooltip("Stop this command; the agent goes on").on_click(move |_, _, cx| {
                let _ = view.update(cx, |view, cx| view.stop_command(from, item.clone(), cx));
            })
        };
        let open = super::card::link(body.at.id("open-terminal"), "Open in Terminal \u{2192}", body.t)
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.open_command_terminal(from, item.clone(), window, cx)));
        h_flex().w_full().gap(px(6.)).child(stop).child(div().flex_1()).child(open)
    }

    /// Run in terminal, and "Show full output →" at the right when the
    /// output is longer than what shows (`cut`).
    fn finished(&self, call: &ToolCall, body: &Body, cut: bool, cx: &mut Context<TaskView>) -> Div {
        let (from, item) = (body.at.from, call.id.clone());
        let (line, dir) = (command_line(call), ran_in(call));
        let run = Btn::new(body.at.id("run-in-terminal"), "Run in terminal")
            .tooltip("Type this command into a new terminal, without running it")
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.type_in_terminal(from, dir.clone(), &line, window, cx)));
        let full = cut.then(|| {
            super::card::link(body.at.id("full-output"), "Show full output \u{2192}", body.t)
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.open_call_output(from, item.clone(), window, cx)))
        });
        h_flex().w_full().gap(px(6.)).child(run).child(div().flex_1()).children(full)
    }
}

impl TaskView {
    /// The name of the agent whose transcript `from` is; `None`: the
    /// task's own.
    fn agent_named(&self, from: From, cx: &App) -> Option<std::sync::Arc<str>> {
        match from {
            From::Shown => self.agent.clone(),
            From::Agent(ix) => self.session.read(cx).subagents().get(ix).map(|agent| agent.name.as_str().into()),
        }
    }

    /// Stop command `item` of `from`'s transcript: it alone is killed, its
    /// agent reads that you stopped it and goes on.
    fn stop_command(&mut self, from: From, item: ItemId, cx: &mut Context<Self>) {
        let agent = self.agent_named(from, cx);
        self.session.update(cx, |session, cx| {
            session.command(Command::StopCall { agent, item }, cx);
        });
    }

    /// The whole output of command `item` of `from`'s transcript, in the
    /// agent's terminal tab.
    fn open_command_terminal(&mut self, from: From, item: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source(from, cx) else { return };
        let agent = self.agent_named(from, cx);
        let Some(feed) = crate::panes::terminal::CommandFeed::new(self.session.clone(), agent, source, item, cx) else { return };
        let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.show_agent_command(feed, window, cx));
        });
    }

    /// The whole output of call `item` of `from`'s transcript, read-only,
    /// in a pane of the code view.
    pub(super) fn open_call_output(&mut self, from: From, item: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source(from, cx) else { return };
        let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_tool_output(source, item, window, cx));
        });
    }

    /// `line` typed into a new terminal where `from`'s agent ran it (its
    /// folder, or `dir` in it), not run.
    fn type_in_terminal(&mut self, from: From, dir: Option<PathBuf>, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source(from, cx) else { return };
        let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
        let folder = source.read(cx).cwd();
        let cwd = dir
            .map(|dir| folder.join(dir))
            .filter(|path| path.is_dir() || crate::remote::is_remote(path))
            .unwrap_or_else(|| folder.to_path_buf());
        let line = line.to_owned();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.type_unrun_in_new_terminal(cwd, &line, window, cx));
        });
    }
}

/// Join colored output lines with `'\n'` into a single selectable styled text
/// element so users can drag-select across multiple lines of command output.
fn selectable_colored_lines(id: impl Into<ElementId>, lines: &[(String, Hsla)], focus: FocusHandle) -> AnyElement {
    let mut joined = String::new();
    let mut highlights = Vec::with_capacity(lines.len());
    for (ix, (line, color)) in lines.iter().enumerate() {
        if ix > 0 {
            joined.push('\n');
        }
        let start = joined.len();
        joined.push_str(line);
        let end = joined.len();
        if start < end {
            highlights.push((start..end, HighlightStyle { color: Some(*color), ..Default::default() }));
        }
    }
    div()
        .w_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .child(SelectableStyledText::new(id, SharedString::from(joined)).highlights(highlights).focus_handle(focus))
        .into_any_element()
}

/// `$ cargo test -p dove-git gutter::` in a dark box, with an optional
/// fold-classified output format badge (`diff`, `json`, `tests`, `paths`, …).
fn command_block(call: &ToolCall, badge: Option<&str>, id: impl Into<ElementId>, focus: FocusHandle, t: &Tokens) -> Div {
    let mut row = h_flex()
        .w_full()
        .gap(px(6.))
        .py(px(4.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(t.shade(0x47))
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .child(div().flex_none().text_color(t.text_faint).child("$"))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(t.text)
                .child(SelectableStyledText::new(id, SharedString::from(command(call))).focus_handle(focus)),
        );
    if let Some(label) = badge {
        row = row.child(
            div()
                .flex_none()
                .px(px(5.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(t.pill_bg)
                .text_size(px(9.5))
                .text_color(t.text_secondary)
                .child(SharedString::from(label.to_owned())),
        );
    }
    row
}

/// Whether `trimmed` reports a non-zero test failure (e.g. `2 failed, 10 passed`
/// or `Tests: 1 failed, 8 passed`) while ignoring `0 failed`.
fn has_nonzero_failure(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    for needle in ["failed", "failing"] {
        let mut cursor = 0;
        while let Some(rel) = lower[cursor..].find(needle) {
            let at = cursor + rel;
            let after_ok = lower.as_bytes().get(at + needle.len()).is_none_or(|b| !b.is_ascii_alphanumeric());
            let before_ok = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
            if before_ok && after_ok {
                let prev = lower[..at].trim_end();
                let count_token = prev.rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
                if count_token != "0" {
                    return true;
                }
            }
            cursor = at + needle.len();
        }
    }
    false
}

/// Strip a leading line number prefix (`42\t`, `42: `, `42 | `) from `Numbered` output
/// so syntax highlighting sees the underlying source code.
fn strip_line_number_prefix(trimmed: &str) -> &str {
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return trimmed;
    }
    let rest = &trimmed[digits..];
    if let Some(after) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('|')).or_else(|| rest.strip_prefix('\t')) {
        after.trim_start()
    } else if rest.starts_with(' ') {
        rest.trim_start()
    } else {
        trimmed
    }
}

/// Format-aware semantic line color from the fold-structured shell classifier.
fn line_color(line: &str, kind: &OutputKind, t: &Tokens, fallback: Hsla) -> Hsla {
    let trimmed = line.trim_start();
    match kind {
        OutputKind::Diff => {
            if trimmed.starts_with("+++") || trimmed.starts_with("---") || trimmed.starts_with("diff --git") {
                t.accent
            } else if trimmed.starts_with("@@") {
                t.syntax.keyword
            } else if line.starts_with('+') {
                t.git_added
            } else if line.starts_with('-') {
                t.git_deleted
            } else {
                fallback
            }
        }
        OutputKind::Json => {
            if trimmed.starts_with('"') && trimmed.contains("\":") {
                t.accent
            } else if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.contains("json") {
                t.syntax.type_
            } else {
                fallback
            }
        }
        OutputKind::TestOutput => {
            if trimmed.contains("FAILED")
                || trimmed.starts_with("FAIL ")
                || trimmed.contains(" FAIL ")
                || trimmed.starts_with("error[")
                || trimmed.starts_with("error:")
                || has_nonzero_failure(trimmed)
            {
                t.error_text
            } else if trimmed.ends_with("... ok")
                || trimmed.starts_with("test result: ok")
                || trimmed.contains("passed")
                || trimmed.starts_with("Finished ")
            {
                t.status_done
            } else if trimmed.starts_with("warning:") || trimmed.starts_with("warning[") {
                t.warning
            } else {
                fallback
            }
        }
        OutputKind::Paths | OutputKind::Matches => {
            if trimmed.starts_with('[') && trimmed.contains("path groups") {
                t.syntax.type_
            } else if trimmed.contains(':') {
                t.syntax.string
            } else {
                t.accent
            }
        }
        OutputKind::Summary => {
            if trimmed.starts_with("OK ") {
                t.status_done
            } else if trimmed.starts_with("M ") || trimmed.starts_with("?? ") {
                t.git_modified
            } else {
                fallback
            }
        }
        OutputKind::File(_) | OutputKind::Rows(_) | OutputKind::Numbered(_) => {
            let code = if matches!(kind, OutputKind::Numbered(_)) { strip_line_number_prefix(trimmed) } else { trimmed };
            if code.starts_with("//") || code.starts_with('#') {
                t.syntax.comment
            } else if code.starts_with("pub ") || code.starts_with("fn ") || code.starts_with("struct ") || code.starts_with("impl ") {
                t.syntax.keyword
            } else {
                fallback
            }
        }
        OutputKind::Markdown => {
            if trimmed.starts_with('#') {
                t.accent
            } else {
                fallback
            }
        }
        OutputKind::Plain => fallback,
    }
}

/// The dark box output lines go in.
fn output_block(t: &Tokens) -> Div {
    v_flex()
        .w_full()
        .py(px(6.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(t.shade(0x47))
        .font_family(t.mono_font.clone())
        .text_size(px(11.))
        .line_height(px(16.))
}

/// A command as its line shows it: the first line of what it ran.
pub(super) fn command(call: &ToolCall) -> String {
    call.title.trim_start_matches("$ ").lines().next().unwrap_or_default().trim().to_string()
}

/// The command line a call ran, whole: its `command` argument, else its
/// title without the prompt sign (a session saved without arguments).
fn command_line(call: &ToolCall) -> String {
    let command = call.input.as_ref().and_then(|input| input.get("command")).and_then(|command| command.as_str());
    match command.filter(|command| !command.trim().is_empty()) {
        Some(command) => command.trim_end().to_owned(),
        None => call.title.strip_prefix("$ ").unwrap_or(&call.title).to_owned(),
    }
}

/// The folder a call ran in, from its `cwd` argument (against its
/// session's folder); `None`: the session's folder.
fn ran_in(call: &ToolCall) -> Option<PathBuf> {
    let dir = call.input.as_ref()?.get("cwd")?.as_str()?.trim();
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

/// The lines a command printed, blank lines and dove's notes left out.
fn printed(output: &str) -> usize {
    live(output, usize::MAX).iter().filter(|line| !line.trim().is_empty() && !is_note(line)).count()
}

/// The last `n` lines of what a command printed as a terminal shows them:
/// colours gone, a line redrawn (`\r`) as its last drawing, trailing blank
/// lines dropped. Only the end of `output` is read when it has them: a
/// running command is drawn ten times a second and can print megabytes.
pub(super) fn live(output: &str, n: usize) -> Vec<String> {
    let mut take = n.saturating_add(8);
    loop {
        let from = output.rmatch_indices('\n').nth(take).map_or(0, |(at, _)| at + 1);
        let lines = last_lines(&output[from..], n);
        if from == 0 || lines.len() >= n {
            return lines;
        }
        take = take.saturating_mul(4);
    }
}

/// [`live`] over the whole of `output`.
fn last_lines(output: &str, n: usize) -> Vec<String> {
    let text = dove_build::ansi::strip(output);
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            line.rsplit('\r').next().unwrap_or(line).trim_end().to_string()
        })
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let from = lines.len().saturating_sub(n);
    lines.split_off(from)
}

/// What failed, from how the call says the command ended
/// ([`ToolCall::exit`]), else from the end of its result.
fn ended(exit: Option<Exit>, output: &str) -> Option<String> {
    match exit {
        Some(Exit::Code(code)) if dove_os::process::crash(code).is_some() => Some("crashed".to_string()),
        Some(Exit::Code(code)) => Some(format!("exit {code}")),
        Some(Exit::Signal(_)) => Some("killed".to_string()),
        Some(Exit::Timeout) => Some("timed out".to_string()),
        Some(Exit::Aborted | Exit::Stopped) | None => failure(output),
    }
}

/// What failed, from the end of the result: "exit 101", "timed out",
/// "crashed", "killed"; `None` when it doesn't say.
pub(super) fn failure(output: &str) -> Option<String> {
    let output = output.trim_end();
    if output.starts_with("[Stopped at the ") {
        return Some("timed out".to_string());
    }
    output.lines().rev().find_map(|line| {
        let line = line.trim();
        if let Some(code) = line.strip_prefix("Exit code ").and_then(|rest| rest.strip_suffix('.')) {
            return code.parse::<i64>().ok().map(|code| format!("exit {code}"));
        }
        if line.starts_with("Exit status 0x") {
            return Some("crashed".to_string());
        }
        line.starts_with("Killed by ").then(|| "killed".to_string())
    })
}

/// What dove adds to a command's output for the model, not what it
/// printed: its exit status, notes and where the full output is.
fn is_note(line: &str) -> bool {
    const NOTES: &[&str] = &[
        "Exit code ",
        "Exit status ",
        "Killed by ",
        "Ran for ",
        "Could not save the full output",
        "The command ended without an exit code",
        "[check:",
        "[delta: ",
        "[Stopped at the ",
        "(no output)",
    ];
    NOTES.iter().any(|note| line.starts_with(note)) || line.contains("artifact://")
}

/// A line of the noise around what failed: a test runner's headings and
/// passing tests, a panic's header (its message follows), the runner's
/// own "error: test failed".
fn is_noise(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty()
        || trimmed == "failures:"
        || trimmed.starts_with("---- ")
        || trimmed.starts_with("note: ")
        || trimmed.starts_with("running ")
        || trimmed.starts_with("test result:")
        || trimmed.starts_with("thread '")
        || trimmed.starts_with("error: test failed")
        || trimmed.ends_with(" ... ok")
        || trimmed.ends_with(" ... ignored")
}

/// A line that says what failed.
fn is_bad(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    line.contains("FAILED")
        || lower.starts_with("error")
        || lower.contains("panicked")
        || lower.contains("assertion")
        || lower.contains("traceback")
        || lower.contains("exception")
        || lower.contains(" failed")
        || lower.starts_with("fatal")
}

/// The lines of a failed command's output that matter, `true` for those
/// that say what failed: each such line with the lines right after it
/// ("  left: 150"), else its last lines.
pub(super) fn matter(output: &str) -> Vec<(String, bool)> {
    let lines: Vec<String> = live(output, usize::MAX).into_iter().filter(|line| !is_note(line)).collect();
    let mut shown: Vec<(String, bool)> = Vec::new();
    let mut ix = 0;
    while ix < lines.len() && shown.len() < MATTER {
        let line = &lines[ix];
        ix += 1;
        // A failing test listed again under "failures:".
        let repeated = shown.iter().any(|(seen, bad)| *bad && seen.contains(line.trim()));
        if is_noise(line) || !is_bad(line) || repeated {
            continue;
        }
        shown.push((line.clone(), true));
        let mut after = 0;
        while ix < lines.len() && after < AFTER && shown.len() < MATTER && !is_noise(&lines[ix]) && !is_bad(&lines[ix]) {
            shown.push((lines[ix].clone(), false));
            ix += 1;
            after += 1;
        }
    }
    if shown.is_empty() {
        let tail = lines.iter().filter(|line| !line.trim().is_empty()).cloned().collect::<Vec<_>>();
        let from = tail.len().saturating_sub(MATTER.min(6));
        return tail[from..].iter().map(|line| (line.clone(), false)).collect();
    }
    shown
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    /// What `bash` returns for a `cargo test` with a failing test.
    const CARGO_FAILED: &str = "   Compiling dove-git v0.1.0\n    Finished `test` profile in 8.42s\n     Running unittests src/lib.rs\n\nrunning 2 tests\ntest gutter::default_delay ... ok\ntest gutter::zero_means_off ... FAILED\n\nfailures:\n\n---- gutter::zero_means_off stdout ----\nthread 'gutter::zero_means_off' panicked at src/gutter.rs:141:5:\nassertion `left == right` failed\n  left: 150ms\n right: 0ns\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n\nfailures:\n    gutter::zero_means_off\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n\nerror: test failed, to rerun pass `--lib`\n\nExit code 101.";

    #[test]
    fn a_failed_command_says_its_exit_code() {
        assert_eq!(failure(CARGO_FAILED).as_deref(), Some("exit 101"));
        assert_eq!(failure("boom\n\nRan for 14 s.\nExit code 3.").as_deref(), Some("exit 3"));
        assert_eq!(failure("[Stopped at the 60 s timeout]\nwaiting…").as_deref(), Some("timed out"));
        assert_eq!(failure("x\n\nExit status 0xC0000005 (access violation).").as_deref(), Some("crashed"));
        assert_eq!(failure("Can't run it: no shell"), None);
    }

    #[test]
    fn a_failed_test_run_shows_the_failure_and_its_values_not_the_noise() {
        let lines = matter(CARGO_FAILED);
        assert_eq!(
            lines,
            vec![
                ("test gutter::zero_means_off ... FAILED".to_string(), true),
                ("assertion `left == right` failed".to_string(), true),
                ("  left: 150ms".to_string(), false),
                (" right: 0ns".to_string(), false),
            ]
        );
    }

    #[test]
    fn a_failure_with_nothing_to_point_at_shows_its_last_lines() {
        let lines = matter("one\ntwo\nthree\n\nExit code 1.");
        assert_eq!(lines, vec![("one".to_string(), false), ("two".to_string(), false), ("three".to_string(), false)]);
    }

    #[test]
    fn a_compile_error_is_what_matters() {
        let lines =
            matter("   Compiling a v0.1.0\nerror[E0425]: cannot find value `x` in this scope\n --> src/main.rs:2:5\n  |\n\nExit code 101.");
        assert_eq!(lines[0], ("error[E0425]: cannot find value `x` in this scope".to_string(), true));
        assert_eq!(lines[1], (" --> src/main.rs:2:5".to_string(), false));
    }

    #[test]
    fn the_live_lines_are_the_last_drawn_and_without_colours() {
        let output = "\u{1b}[32m   Compiling\u{1b}[0m a\nBuilding [=>  ] 1/3\rBuilding [==> ] 2/3\r\ntest a ... ok\ntest b ...";
        assert_eq!(live(output, 3), vec!["Building [==> ] 2/3", "test a ... ok", "test b ..."]);
        assert_eq!(live("a\n\n\n", 5), vec!["a"]);
    }

    #[test]
    fn a_finished_command_types_in_whole_where_it_ran_and_counts_what_it_printed() {
        let input = serde_json::json!({ "command": "cargo build \\\n  --release\n", "cwd": " crates/dove " });
        let mut call = ToolCall {
            id: "c".into(),
            kind: ToolKind::Execute,
            title: "$ cargo build \\".into(),
            status: dove_agents::ToolStatus::Done,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: Some(input),
            exit: None,
        };
        assert_eq!(command_line(&call), "cargo build \\\n  --release");
        assert_eq!(ran_in(&call), Some(PathBuf::from("crates/dove")));
        // A session saved without arguments: its title, the session's folder.
        call.input = None;
        assert_eq!(command_line(&call), "cargo build \\");
        assert_eq!(ran_in(&call), None);
        // Blank lines and dove's notes are not what it printed.
        assert_eq!(printed("one\n\ntwo\nRan for 14 s.\nExit code 1."), 2);
    }

    #[test]
    fn the_live_lines_of_a_long_output_are_read_from_its_end() {
        let mut output = String::new();
        for ix in 0..200_000 {
            output.push_str(&format!("\u{1b}[2mline {ix}\u{1b}[0m\n"));
        }
        output.push_str("\n\n\n");
        for n in [1, 5, 13] {
            assert_eq!(live(&output, n), last_lines(&output, n), "the last {n}");
        }
        // Blank lines at the end take more of it; short outputs are read whole.
        output.push_str(&"\n".repeat(100));
        assert_eq!(live(&output, 5), last_lines(&output, 5));
        assert_eq!(live("a\n\nb", 9), vec!["a", "", "b"]);
    }

    /// The call's own exit wins over what its output says; without one,
    /// the output tells.
    #[test]
    fn a_failed_command_says_how_the_call_ended() {
        assert_eq!(ended(Some(Exit::Code(2)), "cut short").as_deref(), Some("exit 2"));
        assert_eq!(ended(Some(Exit::Code(0xC000_0005_u32 as i32)), "").as_deref(), Some("crashed"));
        assert_eq!(ended(Some(Exit::Signal(9)), "").as_deref(), Some("killed"));
        assert_eq!(ended(Some(Exit::Timeout), "").as_deref(), Some("timed out"));
        assert_eq!(ended(None, CARGO_FAILED).as_deref(), Some("exit 101"));
    }

    #[test]
    fn line_color_flags_pytest_and_jest_failures_red_and_highlights_numbered_code() {
        let t = crate::theme::Tokens::dark();
        let fb = t.text_muted;
        // Failing pytest/Jest summaries containing `passed` must render as errors, not green.
        assert_eq!(line_color("2 failed, 10 passed in 0.4s", &OutputKind::TestOutput, &t, fb), t.error_text);
        assert_eq!(line_color("Tests: 2 failed, 8 passed, 10 total", &OutputKind::TestOutput, &t, fb), t.error_text);
        assert_eq!(line_color("FAIL src/app.test.ts", &OutputKind::TestOutput, &t, fb), t.error_text);
        // Zero failures + passed renders green.
        assert_eq!(line_color("test result: ok. 10 passed; 0 failed", &OutputKind::TestOutput, &t, fb), t.status_done);
        // Numbered code strips leading line numbers before syntax matching.
        assert_eq!(line_color("   42\tpub fn main() {}", &OutputKind::Numbered(Some("rs".into())), &t, fb), t.syntax.keyword);
        assert_eq!(line_color("12: // comment", &OutputKind::Numbered(Some("rs".into())), &t, fb), t.syntax.comment);
    }
}
