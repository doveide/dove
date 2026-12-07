//! A tool step's detail in the work log, opened and closed by a click on its
//! row: what ran (the whole command, or the call's arguments as `key: value`
//! rows), where, how long and how it ended, the last lines of its output in
//! a selectable view, and Show all, Copy command, Copy output and Run in
//! terminal. An open step streams while its call runs.
//!
//! Sessions saved before calls kept their arguments (`input: None`) show
//! the call's title instead.

use std::path::{Path, PathBuf};

use dove_agents::{Exit, Item, ToolCall, ToolKind, ToolStatus};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    text::{TextView, TextViewState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::{AgentPanel, Block, cards, first_line, format_duration};
use crate::{panes::home_relative, theme::Tokens};

/// Output lines an open step shows; Show all opens the rest.
const DETAIL_LINES: usize = 20;
/// Characters of an output line shown before it is cut.
const LINE_CHARS: usize = 200;
/// Characters of an argument's value shown before it is cut.
const ARG_CHARS: usize = 160;
/// The tallest the output gets: about `DETAIL_LINES` lines, so long wrapped
/// lines can't push the chat away. The newest lines stay in view.
const OUTPUT_MAX_HEIGHT: f32 = 420.;

/// The command line a call ran, whole: an `Execute` call's `command`;
/// `None` for other tools and for sessions saved without arguments.
pub(super) fn shell_command(call: &ToolCall) -> Option<&str> {
    match &call.input {
        Some(input) if call.kind == ToolKind::Execute => input.get("command")?.as_str().filter(|command| !command.trim().is_empty()),
        _ => None,
    }
}

/// What a call ran, for its detail and Copy command: the whole command
/// line, else its title without the prompt sign.
pub(super) fn command_text(call: &ToolCall) -> String {
    match shell_command(call) {
        Some(command) => command.trim_end().to_owned(),
        None => call.title.strip_prefix("$ ").unwrap_or(&call.title).to_owned(),
    }
}

/// Where a command ran: its `cwd` argument against the session's folder,
/// else the session's folder.
pub(super) fn call_cwd(call: &ToolCall, session_cwd: &Path) -> PathBuf {
    let dir = call
        .input
        .as_ref()
        .and_then(|input| input.get("cwd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|dir| !dir.is_empty());
    match dir {
        Some(dir) => session_cwd.join(dir),
        None => session_cwd.to_path_buf(),
    }
}

/// How a command ended, as its pill reads, and whether that is a success.
pub(super) fn exit_label(exit: Exit) -> (String, bool) {
    match exit {
        Exit::Code(code) => (format!("exit {code}"), code == 0),
        Exit::Signal(signal) => (format!("signal {signal}"), false),
        Exit::Timeout => ("timed out".to_owned(), false),
        Exit::Aborted => ("aborted".to_owned(), false),
        Exit::Stopped => ("killed".to_owned(), false),
    }
}

/// A call's arguments as `key: value` rows, each value on one line: its
/// first line, cut when long, and how many lines it leaves out.
pub(super) fn arg_rows(input: &Value) -> Vec<(String, String)> {
    match input {
        Value::Object(args) => args
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(key, value)| (key.clone(), fold_value(value)))
            .collect(),
        Value::Null => Vec::new(),
        other => vec![("input".to_owned(), fold_value(other))],
    }
}

fn fold_value(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next().unwrap_or_default();
    let more = lines.count();
    let mut shown = super::clip(first, ARG_CHARS).to_string();
    if more > 0 {
        shown.push_str(&format!(" (+{more} more {})", if more == 1 { "line" } else { "lines" }));
    }
    shown
}

/// The last `count` lines of `output` without escape sequences (a line a
/// progress bar redrew reads as its last drawing), each cut to
/// [`LINE_CHARS`]; and how many lines come before them.
pub(super) fn tail_lines(output: &str, count: usize) -> (String, usize) {
    let output = output.trim_end_matches(['\n', '\r']);
    if output.is_empty() || count == 0 {
        return (String::new(), 0);
    }
    // From the end, so a long output isn't walked to find its last lines.
    let start = output.rmatch_indices('\n').nth(count - 1).map_or(0, |(at, _)| at + 1);
    let before = output[..start].matches('\n').count();
    let stripped = dove_build::ansi::strip(&output[start..]);
    let lines: Vec<String> = stripped
        .split('\n')
        .map(|line| {
            let line = line.trim_end_matches('\r');
            let line = line.rsplit('\r').find(|part| !part.is_empty()).unwrap_or_default();
            super::clip(line, LINE_CHARS).to_string()
        })
        .collect();
    (lines.join("\n"), before)
}

/// `text` as one fenced block of markdown, its fence longer than any run of
/// backticks in it.
fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{text}\n{fence}\n")
}

/// The markdown of a step's open view: the tail of its output, fenced.
fn tail_markdown(call: &ToolCall) -> String {
    let (text, _) = tail_lines(&call.output, DETAIL_LINES);
    if text.is_empty() { String::new() } else { fenced(&text) }
}

impl AgentPanel {
    fn call_markdown(&self, ix: usize, cx: &App) -> String {
        let Some(session) = &self.session else { return String::new() };
        match session.read(cx).items().get(ix) {
            Some(Item::Tool(call)) => tail_markdown(call),
            _ => String::new(),
        }
    }

    fn open_call(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.call_open.contains_key(&ix) {
            let text = self.call_markdown(ix, cx);
            self.call_open.insert(ix, cx.new(|cx| TextViewState::markdown(&text, cx)));
        }
    }

    /// Open or close the detail of tool step `ix`.
    pub(super) fn toggle_call(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.call_open.remove(&ix).is_none() {
            self.open_call(ix, cx);
        }
        self.remeasure_item(ix, cx);
        cx.notify();
    }

    /// Open the work log starting at item `start` on tool step `ix`'s
    /// detail: a click on the command in its summary line.
    pub(super) fn reveal_call(&mut self, start: usize, ix: usize, cx: &mut Context<Self>) {
        self.work_open.insert(start, true);
        self.open_call(ix, cx);
        self.remeasure_where(|block| matches!(block, Block::Work { range, .. } if range.start == start), cx);
        cx.notify();
    }

    /// Bring open step `ix`'s output up to date with its item.
    pub(super) fn refresh_call_view(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(view) = self.call_open.get(&ix).cloned() else { return };
        let text = self.call_markdown(ix, cx);
        view.update(cx, |view, cx| view.set_text(&text, cx));
    }

    /// Tool step `ix`'s row, made to open and close its detail, with a
    /// chevron; the detail under it while open.
    pub(super) fn expandable_step(&self, ix: usize, call: &ToolCall, row: Div, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let open = self.call_open.contains_key(&ix);
        let header = row
            .id(ElementId::NamedInteger("agent-call".into(), ix as u64))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_call(ix, cx)))
            .child(
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(px(12.))
                    .text_color(t.text_muted),
            );
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(header)
            .when(open, |this| this.child(self.render_call_detail(ix, call, t, cx)))
            .into_any_element()
    }

    /// A command's first line in a step's row: as wide as the row lets it
    /// be, cut with an ellipsis, the whole command in its tooltip.
    pub(super) fn command_line(&self, ix: usize, call: &ToolCall, t: &Tokens) -> Stateful<Div> {
        let whole: SharedString = command_text(call).into();
        div()
            .id(ElementId::NamedInteger("agent-call-command".into(), ix as u64))
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .font_family(t.mono_font.clone())
            .text_size(px(12.))
            .text_color(t.text_secondary)
            .child(SharedString::from(first_line(&whole).to_owned()))
            .managed_tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
    }

    /// What a step ran and got back, with its actions.
    fn render_call_detail(&self, ix: usize, call: &ToolCall, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let session = session.read(cx);
        let command = (call.kind == ToolKind::Execute).then(|| command_text(call));
        let runnable = shell_command(call).map(str::to_owned);
        let cwd = call_cwd(call, session.cwd());
        let running = matches!(call.status, ToolStatus::Pending | ToolStatus::Running);
        let duration = call.duration.or_else(|| session.tool_elapsed(&call.id));
        let mono = |text: SharedString, color: Hsla| {
            div()
                .w_full()
                .min_w_0()
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(color)
                .child(text)
        };
        // What ran: the command, else the arguments, else (an old session)
        // the title.
        let what: AnyElement = match (&command, call.input.as_ref().map(arg_rows)) {
            (Some(command), _) => mono(command.clone().into(), t.text).into_any_element(),
            (None, Some(rows)) if !rows.is_empty() => v_flex()
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .children(rows.into_iter().map(|(key, value)| {
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap(px(8.))
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .child(div().flex_none().text_color(t.text_muted).child(format!("{key}:")))
                        .child(div().flex_1().min_w_0().text_color(t.text_secondary).child(value))
                }))
                .into_any_element(),
            (None, _) => mono(call.title.clone().into(), t.text).into_any_element(),
        };
        let exit = call.exit.map(|exit| {
            let (label, ok) = exit_label(exit);
            cards::pill(label, if ok { t.git_added } else { t.danger }, t)
        });
        let meta = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap(px(8.))
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .when(command.is_some(), |this| {
                this.child(
                    h_flex()
                        .min_w_0()
                        .gap(px(4.))
                        .child(Icon::new(IconName::Folder).size(px(11.)))
                        .child(div().min_w_0().child(home_relative(&cwd))),
                )
            })
            .when_some(duration.filter(|_| !running), |this, duration| this.child(format_duration(duration)))
            .children(exit);

        let (_, before) = tail_lines(&call.output, DETAIL_LINES);
        let view = self.call_open.get(&ix).cloned().filter(|_| !call.output.trim().is_empty());
        let output: AnyElement = match view {
            Some(view) => v_flex()
                .w_full()
                .min_w_0()
                .gap(px(4.))
                .when(before > 0, |this| {
                    this.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("{before} earlier {}", if before == 1 { "line" } else { "lines" })),
                    )
                })
                .child(
                    // Past its height the oldest lines give way: the column
                    // ends at the bottom and clips at the top.
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .max_h(px(OUTPUT_MAX_HEIGHT))
                        .justify_end()
                        .overflow_hidden()
                        .child(TextView::new(&view).selectable(true)),
                )
                .into_any_element(),
            None => div()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(if running { "Waiting for output…" } else { "No output" })
                .into_any_element(),
        };

        let hover = t.text;
        let action = |id: &'static str, icon: IconName, label: &'static str| {
            h_flex()
                .id(ElementId::NamedInteger(id.into(), ix as u64))
                .flex_none()
                .gap(px(5.))
                .text_color(t.text_secondary)
                .cursor_pointer()
                .hover(move |this| this.text_color(hover))
                .child(Icon::new(icon).size(px(12.)))
                .child(label)
        };
        let has_output = !call.output.trim().is_empty();
        let copy_what = match (&command, &call.input) {
            (Some(command), _) => Some(("Copy command", command.clone())),
            (None, Some(input)) => serde_json::to_string_pretty(input).ok().map(|text| ("Copy arguments", text)),
            (None, None) => None,
        };
        let id = call.id.clone();
        let footer = h_flex()
            .w_full()
            .flex_wrap()
            .gap_x(px(14.))
            .gap_y(px(4.))
            .text_size(px(11.5))
            .when(has_output, |this| {
                let id = id.clone();
                this.child(action("agent-call-all", IconName::ScrollText, "Show all").on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| this.show_call_output(id.clone(), window, cx),
                )))
            })
            .when_some(copy_what, |this, (label, text)| {
                this.child(
                    action("agent-call-copy", IconName::Copy, label)
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
                )
            })
            .when(has_output, |this| {
                let output = dove_build::ansi::strip(&call.output).into_owned();
                this.child(
                    action("agent-call-copy-output", IconName::Copy, "Copy output")
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(output.clone()))),
                )
            })
            .when_some(runnable, |this, command| {
                let cwd = cwd.clone();
                this.child(action("agent-call-terminal", IconName::SquareTerminal, "Run in terminal").on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| this.type_in_terminal(cwd.clone(), command.clone(), window, cx),
                )))
            });

        v_flex()
            .w_full()
            .min_w_0()
            .pl(px(21.))
            .gap(px(6.))
            .child(what)
            .child(meta)
            .child(output)
            .child(footer)
            .into_any_element()
    }

    /// The whole output of call `id` in a pane of its own.
    fn show_call_output(&self, id: dove_agents::ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_tool_output(session, id, window, cx));
        });
    }

    /// `command` typed into a new terminal in `cwd`, not run.
    fn type_in_terminal(&self, cwd: PathBuf, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.type_unrun_in_new_terminal(cwd, &command, window, cx));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_agents::ToolStatus;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn call(kind: ToolKind, title: &str, input: Option<Value>, output: &str) -> ToolCall {
        ToolCall {
            id: "t".into(),
            kind,
            title: title.into(),
            status: ToolStatus::Done,
            output: output.into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input,
            exit: None,
        }
    }

    #[test]
    fn a_command_is_shown_whole_and_an_old_session_falls_back_to_its_title() {
        let ran = call(
            ToolKind::Execute,
            "$ cargo build --release",
            Some(json!({ "command": "cargo build --release \\\n  --features gpu\n", "cwd": "crates/dove" })),
            "",
        );
        assert_eq!(shell_command(&ran), Some("cargo build --release \\\n  --features gpu\n"));
        assert_eq!(command_text(&ran), "cargo build --release \\\n  --features gpu");
        assert_eq!(call_cwd(&ran, Path::new("/repo")), Path::new("/repo/crates/dove"));

        let old = call(ToolKind::Execute, "$ cargo test", None, "ok");
        assert_eq!(shell_command(&old), None, "nothing to run again");
        assert_eq!(command_text(&old), "cargo test");
        assert_eq!(call_cwd(&old, Path::new("/repo")), Path::new("/repo"));
        assert_eq!(tail_markdown(&old), "```\nok\n```\n", "its output still shows");

        let search = call(ToolKind::Search, "search: fn main", Some(json!({ "command": "x" })), "");
        assert_eq!(shell_command(&search), None, "only commands run in a terminal");
    }

    #[test]
    fn arguments_become_rows_with_long_values_folded() {
        let long = "x".repeat(ARG_CHARS + 10);
        let mut rows = arg_rows(&json!({ "path": "src/main.rs", "limit": 40, "skip": null, "text": "one\ntwo\nthree", "long": long }));
        // In the call's order where serde_json keeps it; sorted to compare.
        rows.sort();
        assert_eq!(
            rows,
            vec![
                ("limit".to_owned(), "40".to_owned()),
                ("long".to_owned(), format!("{}…", "x".repeat(ARG_CHARS))),
                ("path".to_owned(), "src/main.rs".to_owned()),
                ("text".to_owned(), "one (+2 more lines)".to_owned()),
            ]
        );
        assert_eq!(arg_rows(&json!("plain")), vec![("input".to_owned(), "plain".to_owned())]);
        assert!(arg_rows(&Value::Null).is_empty());
    }

    #[test]
    fn every_way_a_command_ends_reads_as_a_pill() {
        assert_eq!(exit_label(Exit::Code(0)), ("exit 0".to_owned(), true));
        assert_eq!(exit_label(Exit::Code(101)), ("exit 101".to_owned(), false));
        assert_eq!(exit_label(Exit::Signal(9)), ("signal 9".to_owned(), false));
        assert_eq!(exit_label(Exit::Timeout), ("timed out".to_owned(), false));
        assert_eq!(exit_label(Exit::Aborted), ("aborted".to_owned(), false));
        assert_eq!(exit_label(Exit::Stopped), ("killed".to_owned(), false));
    }

    #[test]
    fn the_tail_is_the_last_lines_without_escapes_or_redraws() {
        let output: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let (tail, before) = tail_lines(&output, 3);
        assert_eq!((tail.as_str(), before), ("line 28\nline 29\nline 30", 27));
        assert_eq!(tail_lines("a\nb\n\n", 5), ("a\nb".to_owned(), 0));
        assert_eq!(tail_lines("", 5), (String::new(), 0));
        assert_eq!(tail_lines("\u{1b}[32mok\u{1b}[0m\n 10%\r 50%\r100%\r\n", 5), ("ok\n100%".to_owned(), 0));
        let wide = "y".repeat(LINE_CHARS + 1);
        assert_eq!(tail_lines(&wide, 1).0.chars().count(), LINE_CHARS + 1, "cut, with an ellipsis");
    }

    #[test]
    fn output_with_fences_gets_a_longer_fence() {
        assert_eq!(fenced("plain"), "```\nplain\n```\n");
        assert_eq!(fenced("```rust\nx\n```"), "````\n```rust\nx\n```\n````\n");
    }
}
