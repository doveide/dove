//! A read: "Read  gutter.rs  settings.rs  0.3s" (a chip a file, "Read 3
//! files" from three on, "gutter.rs lines 38–52" for one file read in
//! part); opened, each file with the lines it read ("lines 30–88", "whole
//! file"), a click opening and highlighting that section in the editor
//! ("Read and Searched, opened").

use std::path::{Path, PathBuf};

use dove_agents::{ToolCall, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use serde_json::Value;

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
                let detail = lines_read(call).into_iter().next().and_then(|(_, lines)| lines).filter(|lines| lines.starts_with("line"));
                step.range = detail.as_deref().and_then(line_span);
                step.detail = detail.map(SharedString::from);
                step.object = Object::Files(files);
            }
            // Opened, the files are listed under it: "Read 2 files". Keep the
            // file chips visible when a failed read opens to its error box.
            2 => {
                if !matches!(step.end, End::Failed(_)) {
                    step.opened = Some(Object::Note("2 files".into()));
                }
                step.object = Object::Files(files);
            }
            many => step.object = Object::Note(format!("{many} files").into()),
        }
        step
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        if matches!(step.end, End::Failed(_)) && !call.output.trim().is_empty() {
            return None;
        }
        let t = body.t;
        let from = body.at.from;
        let rows = lines_read(call).into_iter().enumerate().map(|(ix, (path, lines))| {
            let name = SharedString::from(file_name(&path));
            let spans = lines.as_deref().map(line_spans).unwrap_or_default();
            let primary = spans.first().copied();
            let label = format!("Open {name}{}", lines.as_deref().map(|lines| format!(", {lines}")).unwrap_or_default());
            let hover = t.surface_hover;
            let pill_hover = t.border_default;
            let row_path = path.clone();
            let mut row = h_flex()
                .id(body.at.id(&format!("read-{ix}")))
                .control(accesskit::Role::Link, label, t)
                .gap(px(6.))
                .h(px(16.))
                .rounded(px(3.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(crate::panes::file_icon(&path, t.text_muted, t).size(px(14.)))
                .child(div().flex_none().text_size(px(11.5)).text_color(t.text).child(name))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_file_range_from(from, row_path.clone(), primary, window, cx)
                }));
            if spans.len() > 1 {
                row = row.child(h_flex().min_w_0().gap(px(4.)).overflow_hidden().children(spans.into_iter().enumerate().map(
                    |(span_ix, span)| {
                        let span_label = format_span(span);
                        let span_path = path.clone();
                        let aria = format!("Open {}, {span_label}", file_name(&span_path));
                        div()
                            .id(body.at.id(&format!("read-{ix}-span-{span_ix}")))
                            .control(accesskit::Role::Link, aria, t)
                            .flex_none()
                            .px(px(4.))
                            .rounded(px(3.))
                            .bg(t.surface_subtle)
                            .hover(move |this| this.bg(pill_hover))
                            .text_size(px(10.5))
                            .text_color(t.text_muted)
                            .child(SharedString::from(span_label))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_file_range_from(from, span_path.clone(), Some(span), window, cx);
                            }))
                    },
                )));
            } else if let Some(lines) = lines {
                row = row.child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(lines)));
            }
            row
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
/// ("lines 30–88 of 120" under each file), else from its input arguments
/// (`offset`/`limit`, `start_line`/`end_line`, `ranges`, `paths`), else from
/// its title selector (`read: src/a.rs:30-88`, `#L30-88`): "lines 30–88",
/// "whole file"; `None` when none says.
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
                found => found.iter().find(|(name, _)| path_matches(&path, name)).map(|(_, text)| *text),
            };
            let lines = text
                .and_then(footer_lines)
                .or_else(|| call.input.as_ref().and_then(|input| input_lines(input, &path)))
                .or_else(|| selector_lines(&call.title));
            (path, lines)
        })
        .collect()
}

fn path_matches(path: &Path, candidate: &str) -> bool {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return false;
    }
    let normalized = candidate.replace('\\', "/");
    path.ends_with(Path::new(candidate))
        || path.ends_with(Path::new(&normalized))
        || file_name(path) == Path::new(&normalized).file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
}

/// Extract a human-readable line range ("lines 30–88", "line 42",
/// "lines 10–40, 200–230") from a read tool's JSON input arguments.
fn input_lines(input: &Value, path: &Path) -> Option<String> {
    if let Some(entries) = input.get("paths").and_then(Value::as_array) {
        let entry = entries.iter().find(|entry| {
            entry
                .get("path")
                .or_else(|| entry.get("file_path"))
                .and_then(Value::as_str)
                .is_some_and(|candidate| path_matches(path, candidate))
        })?;
        return single_input_lines(entry);
    }
    single_input_lines(input)
}

fn single_input_lines(input: &Value) -> Option<String> {
    if let Some(ranges) = input.get("ranges").and_then(Value::as_array) {
        let mut parsed = Vec::new();
        for item in ranges {
            if let Some(pair) = item.as_array()
                && pair.len() >= 2
                && let (Some(start), Some(end)) = (as_line(pair.first()), as_line(pair.get(1)))
            {
                parsed.push((start, end.max(start)));
            }
        }
        if !parsed.is_empty() {
            return Some(format_spans(&parsed));
        }
    }

    let start = as_line(input.get("start_line")).or_else(|| as_line(input.get("StartLine"))).or_else(|| as_line(input.get("startLine")));
    let end = as_line(input.get("end_line")).or_else(|| as_line(input.get("EndLine"))).or_else(|| as_line(input.get("endLine")));
    if let Some(start) = start {
        return Some(format_spans(&[(start, end.map_or(start, |end| end.max(start)))]));
    }

    let offset = as_line(input.get("offset")).or_else(|| as_line(input.get("line")));
    let limit = as_line(input.get("limit"));
    match (offset, limit) {
        (Some(start), Some(limit)) => {
            let end = start.saturating_add(limit.saturating_sub(1));
            Some(format_spans(&[(start, end)]))
        }
        (Some(start), None) if start > 1 => Some(format_spans(&[(start, start)])),
        (None, Some(limit)) => Some(format_spans(&[(1, limit)])),
        _ => None,
    }
}

fn as_line(value: Option<&Value>) -> Option<u32> {
    value.and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0)
}

fn format_spans(spans: &[(u32, u32)]) -> String {
    if spans.len() == 1 && spans[0].0 == spans[0].1 {
        return format!("line {}", spans[0].0);
    }
    let body = spans.iter().map(|&span| format_span(span)).collect::<Vec<_>>().join(", ");
    format!("lines {body}")
}

/// Format a single 1-based span as "30–88" or "42".
pub(super) fn format_span((start, end): (u32, u32)) -> String {
    if end > start { format!("{start}–{end}") } else { start.to_string() }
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

/// The lines a title's path selects: `read: src/a.rs:30-88`,
/// `Analyzed tray.rs #L120-154`, or `Read src/a.rs#L30-L88`.
fn selector_lines(title: &str) -> Option<String> {
    let title = title.trim();
    if let Some((_, fragment)) = title.rsplit_once('#') {
        let token = fragment.split_whitespace().next().unwrap_or("");
        if let Some(span) = parse_hash_span(token) {
            return Some(format_spans(&[span]));
        }
    }
    let body = title.strip_prefix("read: ").unwrap_or(title);
    let (prefix, selector) = body.rsplit_once(':')?;
    // Ignore Windows drive letters like `C:\foo` or bare tool prefixes like `read: foo.rs`.
    if prefix.len() == 1 && prefix.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let selector = selector.trim();
    let span = parse_dash_span(selector)?;
    Some(format_spans(&[span]))
}

fn parse_hash_span(token: &str) -> Option<(u32, u32)> {
    let rest = token.strip_prefix(['L', 'l'])?;
    if let Some((start, end)) = rest.split_once(['-', '–']) {
        let start = parse_positive_u32(start)?;
        let end = parse_positive_u32(end.strip_prefix(['L', 'l']).unwrap_or(end))?;
        Some((start, end.max(start)))
    } else {
        let line = parse_positive_u32(rest)?;
        Some((line, line))
    }
}

fn parse_dash_span(token: &str) -> Option<(u32, u32)> {
    if let Some((start, end)) = token.split_once(['-', '–']) {
        let start = parse_positive_u32(start)?;
        let end = parse_positive_u32(end)?;
        Some((start, end.max(start)))
    } else {
        let line = parse_positive_u32(token)?;
        Some((line, line))
    }
}

fn parse_positive_u32(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit() || c == ',') {
        return None;
    }
    trimmed.replace(',', "").parse::<u32>().ok().filter(|&n| n > 0)
}

/// Every 1-based inclusive `(start, end)` span in `"lines 30–88"`,
/// `"lines 1,200–1,350"`, `"lines 2–3, 40–41"`, or `"line 42"`.
/// Returns an empty list for `"whole file"` or non-line text.
pub(super) fn line_spans(lines: &str) -> Vec<(u32, u32)> {
    let trimmed = lines.trim();
    let Some(rest) = trimmed.strip_prefix("lines ").or_else(|| trimmed.strip_prefix("line ")) else {
        return Vec::new();
    };
    rest.split(", ").filter_map(parse_dash_span).collect()
}

/// The first 1-based inclusive `(start, end)` line span of `"lines 30–88"`.
pub(super) fn line_span(lines: &str) -> Option<(u32, u32)> {
    line_spans(lines).into_iter().next()
}

/// The first line number of `"lines 30–88"` (including thousands commas).
#[cfg(test)]
pub(super) fn first_line(lines: &str) -> Option<u32> {
    line_span(lines).map(|(start, _)| start)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use dove_agents::{ToolCall, ToolKind, ToolStatus};
    use serde_json::json;

    use super::*;

    fn read_call(title: &str, path: &str, output: &str, input: Option<Value>) -> ToolCall {
        ToolCall {
            id: "r1".into(),
            kind: ToolKind::Read,
            title: title.into(),
            status: ToolStatus::Done,
            output: output.into(),
            locations: vec![path.into()],
            diff: None,
            duration: None,
            card: None,
            input,
            exit: None,
        }
    }

    #[test]
    fn line_spans_parses_single_multi_and_comma_formatted_ranges() {
        assert_eq!(line_spans("lines 30–88"), vec![(30, 88)]);
        assert_eq!(line_spans("lines 30-88"), vec![(30, 88)]);
        assert_eq!(line_spans("line 42"), vec![(42, 42)]);
        assert_eq!(line_spans("lines 1,200–1,350"), vec![(1200, 1350)]);
        assert_eq!(line_spans("lines 2–3, 40–41"), vec![(2, 3), (40, 41)]);
        assert_eq!(line_spans("lines 1,000–1,020, 2,300–2,310"), vec![(1000, 1020), (2300, 2310)]);
        assert_eq!(line_spans("whole file"), vec![]);
        assert_eq!(first_line("lines 2,300–2,310"), Some(2300));
    }

    #[test]
    fn lines_read_falls_back_to_tool_input_and_hash_title_selectors() {
        // ACP / Claude Code style offset+limit without Flock footer.
        let acp = read_call(
            "Read tray.rs",
            "crates/dove/src/notify/tray.rs",
            "",
            Some(json!({ "file_path": "tray.rs", "offset": 120, "limit": 35 })),
        );
        assert_eq!(lines_read(&acp), vec![("crates/dove/src/notify/tray.rs".into(), Some("lines 120–154".to_string()))]);

        // StartLine / EndLine input (e.g. view_file / ACP agents).
        let ranged = read_call("Read tray.rs", "src/tray.rs", "", Some(json!({ "StartLine": 120, "EndLine": 154 })));
        assert_eq!(lines_read(&ranged), vec![("src/tray.rs".into(), Some("lines 120–154".to_string()))]);

        // Multi-range input while still running.
        let multi_range =
            read_call("read: src/a.rs", "src/a.rs", "", Some(json!({ "path": "src/a.rs", "ranges": [[10, 40], [200, 230]] })));
        assert_eq!(lines_read(&multi_range), vec![("src/a.rs".into(), Some("lines 10–40, 200–230".to_string()))]);

        // Multi-file paths array input.
        let mut batch = read_call(
            "read",
            "src/a.rs",
            "",
            Some(
                json!({ "paths": [{ "path": "src/a.rs", "offset": 10, "limit": 20 }, { "path": "src/b.rs", "offset": 50, "limit": 10 }] }),
            ),
        );
        batch.locations = vec!["src/a.rs".into(), "src/b.rs".into()];
        assert_eq!(
            lines_read(&batch),
            vec![("src/a.rs".into(), Some("lines 10–29".to_string())), ("src/b.rs".into(), Some("lines 50–59".to_string()))]
        );

        // `#L730-860` title selector.
        let hash = read_call("Analyzed lsp.rs #L730-860", "src/lsp.rs", "", None);
        assert_eq!(lines_read(&hash), vec![("src/lsp.rs".into(), Some("lines 730–860".to_string()))]);

        // Footer takes precedence over input (e.g. clamped to EOF).
        let footer_wins = read_call(
            "read: src/a.rs",
            "src/a.rs",
            "  120 | fn x() {}\nlines 120–130 of 130 · v1",
            Some(json!({ "path": "src/a.rs", "offset": 120, "limit": 100 })),
        );
        assert_eq!(lines_read(&footer_wins), vec![("src/a.rs".into(), Some("lines 120–130".to_string()))]);
    }
}
