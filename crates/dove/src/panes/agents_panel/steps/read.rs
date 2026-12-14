//! A read: "Read  gutter.rs  settings.rs  0.3s" (a chip a file, "Read 3
//! files" from three on, "gutter.rs lines 38–52" for one file read in
//! part); opened, each file with the lines it read ("lines 30–88", "whole
//! file"), a click opening it there ("Read and Searched, opened").

use std::path::{Path, PathBuf};

use dove_agents::{ToolCall, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::{Body, End, GroupLine, Kind, Object, Step, count, file_name, group_end, paths_of};
use crate::kit::Control as _;
use crate::panes::agents_panel::task_view::TaskView;

pub(super) struct Read;

impl Kind for Read {
    fn id(&self) -> &'static str {
        "read"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        call.kind == ToolKind::Read
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        let files = paths_of(call);
        step.opens = !files.is_empty() && step.end != End::Running;
        match files.len() {
            0 => {}
            1 => {
                step.detail = lines_read(call)
                    .into_iter()
                    .next()
                    .and_then(|(_, lines)| lines)
                    .filter(|lines| lines.starts_with("line"))
                    .map(SharedString::from);
                step.object = Object::Files(files);
            }
            // Opened, the files are listed under it: "Read 2 files".
            2 => {
                step.opened = Some(Object::Note("2 files".into()));
                step.object = Object::Files(files);
            }
            many => step.object = Object::Note(format!("{many} files").into()),
        }
        step
    }

    fn body(&self, call: &ToolCall, _: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let t = body.t;
        let rows =
            lines_read(call).into_iter().enumerate().map(|(ix, (path, lines))| {
                let name = SharedString::from(file_name(&path));
                let line = lines.as_deref().and_then(first_line).unwrap_or(0);
                let label = format!("Open {name}{}", lines.as_deref().map(|lines| format!(", {lines}")).unwrap_or_default());
                let hover = t.veil(0x0d);
                h_flex()
                    .id(body.at.id(&format!("read-{ix}")))
                    .control(accesskit::Role::Link, label, t)
                    .gap(px(6.))
                    .h(px(14.))
                    .rounded(px(3.))
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .child(crate::panes::file_icon(&path, t.text_muted, t).size(px(14.)))
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text).child(name))
                    .children(lines.map(|lines| {
                        div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(lines))
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file_at(path.clone(), line, window, cx)))
            });
        Some(v_flex().w_full().pl(px(body.indent)).gap(px(5.)).children(rows).into_any_element())
    }

    fn group(&self, calls: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        GroupLine {
            icon: IconName::FileText,
            verb: "Read".into(),
            object: Object::Note(count(files(calls).len(), "file", "files").into()),
            counts: None,
            end: group_end(steps),
        }
    }

    fn tally(&self, calls: &[&ToolCall]) -> Option<String> {
        Some(format!("read {}", count(files(calls).len().max(1), "file", "files")))
    }
}

/// The files `calls` read, each once.
fn files(calls: &[&ToolCall]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    for path in calls.iter().flat_map(|call| paths_of(call)) {
        if !files.contains(&path) {
            files.push(path);
        }
    }
    files
}

/// Each file a read read with the lines it read, as its result says them
/// ("lines 30–88 of 120" under each file): "lines 30–88", "whole file";
/// `None` when the result doesn't say (still running, or cut).
pub(in crate::panes::agents_panel) fn lines_read(call: &ToolCall) -> Vec<(PathBuf, Option<String>)> {
    let paths = paths_of(call);
    // `paths` reads put each file under "== src/a.rs ==".
    let mut sections: Vec<(&str, &str)> = Vec::new();
    let mut rest = call.output.as_str();
    while let Some(at) = rest.find("== ") {
        let line_end = rest[at..].find('\n').map_or(rest.len(), |end| at + end);
        let header = &rest[at..line_end];
        if !(at == 0 || rest[..at].ends_with('\n')) || !header.ends_with(" ==") || header.len() < 6 {
            rest = &rest[line_end..];
            continue;
        }
        let name = header[3..header.len() - 3].trim();
        let body = &rest[line_end..];
        let next = body.find("\n== ").map_or(body.len(), |end| end + 1);
        sections.push((name, &body[..next]));
        rest = &body[next..];
    }
    paths
        .into_iter()
        .map(|path| {
            let text = match sections.as_slice() {
                [] => Some(call.output.as_str()),
                found => found.iter().find(|(name, _)| path.ends_with(Path::new(name)) || file_name(&path) == *name).map(|(_, text)| *text),
            };
            let lines = text.and_then(footer_lines).or_else(|| selector_lines(&call.title));
            (path, lines)
        })
        .collect()
}

/// "lines 30–88 of 120" (a read's last line, maybe with more after " · ")
/// read as "lines 30–88", or "whole file" when it is all of them.
fn footer_lines(text: &str) -> Option<String> {
    let line = text.lines().rev().map(str::trim).find(|line| line.starts_with("lines ") || line.starts_with("line "))?;
    let first = line.split(" · ").next()?;
    let (spans, total) = first.split_once(' ')?.1.rsplit_once(" of ")?;
    let total = total.replace(',', "");
    if spans.replace(',', "") == format!("1–{total}") || (total == "1" && spans == "1") {
        return Some("whole file".to_string());
    }
    Some(if spans.contains(['–', ',']) { format!("lines {spans}") } else { format!("line {spans}") })
}

/// The lines a title's path selects: `read: src/a.rs:30-88`.
fn selector_lines(title: &str) -> Option<String> {
    let (_, selector) = title.strip_prefix("read: ")?.rsplit_once(':')?;
    let selector = selector.trim();
    (!selector.is_empty() && selector.chars().all(|c| c.is_ascii_digit() || c == '-'))
        .then(|| if selector.contains('-') { format!("lines {}", selector.replace('-', "–")) } else { format!("line {selector}") })
}

/// The first line number of "lines 30–88".
pub(super) fn first_line(lines: &str) -> Option<u32> {
    let digits: String = lines.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}
