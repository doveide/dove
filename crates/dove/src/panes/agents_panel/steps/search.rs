//! A search: `Searched "refresh_gutter"  0.2s`; opened, what it found ("3
//! matches in 2 files") and its hits ("gutter.rs:48  …refresh_gutter(cx));"),
//! a click opening the file at the hit ("Read and Searched, opened").

use dove_agents::{ToolCall, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::{Body, End, GroupLine, Kind, Object, Step, count, group_end};
use crate::kit::Control as _;
use crate::panes::agents_panel::task_view::TaskView;

/// The hits an opened search lists.
const HITS: usize = 8;

pub(super) struct Search;

impl Kind for Search {
    fn id(&self) -> &'static str {
        "search"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        call.kind == ToolKind::Search
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        step.icon = IconName::Search;
        step.verb = if step.end == End::Running { "Searching" } else { "Searched" }.into();
        if let Some(query) = query(&call.title) {
            step.object = Object::Code(query.into());
        }
        let found = found(&call.output);
        step.opens = step.end != End::Running && (found.total.is_some() || !found.hits.is_empty());
        step
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        if matches!(step.end, End::Failed(_)) {
            return None;
        }
        let found = found(&call.output);
        if found.total.is_none() && found.hits.is_empty() {
            return None;
        }
        let t = body.t;
        let cwd = body.view.source(body.at.from, cx).map(|source| source.read(cx).cwd().to_path_buf()).unwrap_or_default();
        let needle = query(&call.title).map(|query| literal(&query)).unwrap_or_default();
        let hits = found.hits.into_iter().take(HITS).enumerate().map(|(ix, hit)| {
            let place = SharedString::from(format!("{}:{}", hit.file_name(), hit.line));
            let path = cwd.join(&hit.path);
            let line = hit.line;
            let hover = t.surface_hover;
            h_flex()
                .id(body.at.id(&format!("hit-{ix}")))
                .control(accesskit::Role::Link, format!("Open {place}"), t)
                .w_full()
                .gap(px(8.))
                .h(px(15.))
                .rounded(px(3.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .child(div().flex_none().text_color(t.blue).child(place))
                .child(div().min_w_0().truncate().text_color(t.text_secondary).child(SharedString::from(around(&hit.text, &needle))))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file_at(path.clone(), line, window, cx)))
        });
        Some(
            v_flex()
                .w_full()
                .pl(px(body.indent))
                .gap(px(5.))
                .children(found.total.map(|total| div().text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(total))))
                .children(hits)
                .into_any_element(),
        )
    }

    fn group(&self, _: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        GroupLine {
            icon: IconName::Search,
            verb: "Searched".into(),
            object: Object::Note(format!("{} times", steps.len()).into()),
            counts: None,
            end: group_end(steps),
        }
    }

    fn tally(&self, calls: &[&ToolCall]) -> Option<String> {
        Some(count(calls.len(), "search", "searches"))
    }
}

/// What a search looked for, as its line shows it: `"fn main"` (quoted, as
/// its title has it), a pattern.
pub(in crate::panes::agents_panel) fn query(title: &str) -> Option<String> {
    let (tool, rest) = title.split_once(": ")?;
    if tool == "search" && rest.starts_with('"') {
        // `"fn main" in src`: the query is quoted, escapes and all.
        let mut escaped = false;
        for (at, c) in rest.char_indices().skip(1) {
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => return Some(rest[..=at].to_string()),
                _ => escaped = false,
            }
        }
        return Some(rest.to_string());
    }
    let what = rest.split(" in ").next().unwrap_or(rest).trim();
    Some(if tool == "grep" { format!("\"{what}\"") } else { what.to_string() })
}

/// The text a query looks for: its quotes and escapes gone.
fn literal(query: &str) -> String {
    let inner = query.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(query);
    inner.replace("\\\"", "\"").replace("\\\\", "\\")
}

/// A hit's text, from its match when the match starts far into the line
/// ("…refresh_gutter(cx));"), so the match shows in a narrow panel.
pub(in crate::panes::agents_panel) fn around(text: &str, needle: &str) -> String {
    /// The characters before a match a hit keeps whole.
    const LEAD: usize = 10;
    if needle.is_empty() {
        return text.to_string();
    }
    // ASCII lowercasing keeps byte offsets, so `at` is one in `text` too.
    let at = text.find(needle).or_else(|| text.to_ascii_lowercase().find(&needle.to_ascii_lowercase()));
    match at {
        Some(at) if text[..at].chars().count() > LEAD => format!("…{}", &text[at..]),
        _ => text.to_string(),
    }
}

/// A hit: the file as the search names it, the line, its text.
#[derive(Debug, PartialEq)]
pub(in crate::panes::agents_panel) struct Hit {
    pub path: String,
    pub line: u32,
    pub text: String,
}

impl Hit {
    fn file_name(&self) -> &str {
        self.path.rsplit(['/', '\\']).next().unwrap_or(&self.path)
    }
}

/// What a search's result says: "3 matches in 2 files", and its hits.
#[derive(Debug, Default, PartialEq)]
pub(in crate::panes::agents_panel) struct Found {
    pub total: Option<String>,
    pub hits: Vec<Hit>,
}

/// A search's result read: blocks of "src/a.rs — 2 matches" over numbered
/// rows ("  48 | text" a hit, "  47 : text" around one), and the total
/// after them.
pub(in crate::panes::agents_panel) fn found(output: &str) -> Found {
    let mut found = Found::default();
    let mut file: Option<&str> = None;
    for line in output.lines() {
        if let Some((path, _)) = line.split_once(" — ").filter(|(path, rest)| !path.starts_with(' ') && rest.contains("match")) {
            file = Some(path);
            continue;
        }
        let trimmed = line.trim_start();
        let digits = trimmed.len() - trimmed.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0
            && let Some(file) = file
            && let Some(text) = trimmed[digits..].strip_prefix(" |")
            && let Ok(number) = trimmed[..digits].parse()
        {
            found.hits.push(Hit { path: file.to_string(), line: number, text: text.trim().to_string() });
            continue;
        }
        if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) && trimmed.contains(" in ") && trimmed.contains("match") {
            found.total = Some(trimmed.split(" · ").next().unwrap_or(trimmed).to_string());
            file = None;
        }
        if trimmed.starts_with("No matches") {
            found.total = Some(trimmed.trim_end_matches('.').to_string());
        }
    }
    found
}
