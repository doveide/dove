//! Tools of MCP servers (section "MCP: tools from outside Dove", cells
//! 199611–199763). A call reads by the server it comes from and what it
//! does: "GitHub  create issue  MCP  1.2s"; opened, the arguments it was
//! sent, what came back ("↳ Created #482") and the tool's code name
//! (`mcp__github_create_issue`). A lookup of the servers' tools (`mcp_search`)
//! reads "Looked for a tool "create issue"" and opens to the tools it
//! found, the one the agent then called checked. A long log folds the
//! calls per server ("GitHub  create issue 3 times").
//!
//! Server names come from the server's id ([`server_title`]: `github` is
//! GitHub), tool names from the tool's ([`tool_words`]: `create_issue` is
//! "create issue"). The first-use question is the approvals card's (it
//! names the server: "Wants to use GitHub"); a server that needs sign-in
//! or stopped answering is a notice, drawn here as a card with its fix
//! ([`notice`]).

mod notice;

use dove_agent::mcp::{mcp_tool_name, server_title, tool_words};
use dove_agents::{Item, McpCard, ToolCall, ToolCard};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(in crate::panes::agents_panel) use notice::notice;

use super::{Badge, Body, End, GroupLine, Kind, Object, Step, Tone, group_end, tool_is};
use crate::kit::Control as _;
use crate::panes::agents_panel::task_view::TaskView;
use crate::theme::Tokens;

/// The tools an opened lookup lists.
const HITS: usize = 6;
/// Characters of an argument an opened call shows.
const VALUE_CHARS: usize = 200;
/// Characters of what came back an opened call shows.
const RESULT_CHARS: usize = 160;

pub(super) struct Mcp;

impl Kind for Mcp {
    fn id(&self) -> &'static str {
        "mcp"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        call.title.starts_with("mcp__")
            || matches!(call.card, Some(ToolCard::Mcp(_)))
            || tool_is(call, "mcp_search")
            || tool_is(call, "mcp_describe")
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        let running = step.end == End::Running;
        match what(call) {
            What::Call { server, mcp_name, .. } => {
                step.icon = IconName::Plug;
                step.verb = server_title(&server).into();
                step.object = Object::Name(tool_words(&mcp_name).into());
                step.badge = Some(Badge { label: "MCP".into(), tone: Tone::Quiet, tag: true });
                step.opens = true;
            }
            What::Search { query } => {
                step.icon = IconName::Search;
                step.verb = if running { "Looking for a tool" } else { "Looked for a tool" }.into();
                step.object = query.map_or(Object::Nothing, |query| Object::Code(format!("\"{query}\"").into()));
                step.opens = !running && matches!(call.card, Some(ToolCard::Mcp(McpCard::Search { .. })));
            }
            What::Describe => {
                step.icon = IconName::Search;
                step.verb = if running { "Reading about a tool" } else { "Read about a tool" }.into();
                step.object = Object::Nothing;
            }
        }
        step
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        match &call.card {
            Some(ToolCard::Mcp(McpCard::Search { hits, .. })) => {
                let picked = body.view.source(body.at.from, cx).and_then(|source| picked(source.read(cx).items(), body.at.item));
                Some(hits_view(hits, picked.as_deref(), body))
            }
            _ => match what(call) {
                What::Call { name, .. } => Some(call_view(call, step, &name, body)),
                _ => None,
            },
        }
    }

    fn group_key(&self, call: &ToolCall) -> SharedString {
        match what(call) {
            What::Call { server, .. } => format!("mcp:{server}").into(),
            _ => "mcp:lookups".into(),
        }
    }

    fn group(&self, calls: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        let end = group_end(steps);
        let mut tools: Vec<String> = Vec::new();
        let mut server = None;
        for call in calls {
            if let What::Call { server: of, mcp_name, .. } = what(call) {
                server.get_or_insert(of);
                if !tools.contains(&mcp_name) {
                    tools.push(mcp_name);
                }
            }
        }
        match server {
            Some(server) => GroupLine {
                icon: IconName::Plug,
                verb: server_title(&server).into(),
                object: Object::Note(fold_note(&tools, calls.len()).into()),
                counts: None,
                end,
            },
            None => GroupLine {
                icon: IconName::Search,
                verb: "Looked for tools".into(),
                object: Object::Note(times(calls.len()).into()),
                counts: None,
                end,
            },
        }
    }

    fn tally(&self, calls: &[&ToolCall]) -> Option<String> {
        let mut servers: Vec<String> = Vec::new();
        for call in calls {
            if let What::Call { server, .. } = what(call) {
                let title = server_title(&server);
                if !servers.contains(&title) {
                    servers.push(title);
                }
            }
        }
        Some(match servers.as_slice() {
            [] => "looked for a tool".to_string(),
            [one] => format!("used {one}"),
            [rest @ .., last] => format!("used {} and {last}", rest.join(", ")),
        })
    }
}

/// What an MCP step is.
#[derive(Debug, PartialEq)]
enum What {
    /// A call of the tool `mcp_name` of `server`, `name` in dove's tool list.
    Call { server: String, mcp_name: String, name: String },
    /// A lookup of the servers' tools, and what it looked for.
    Search { query: Option<String> },
    /// Reading tools' descriptions.
    Describe,
}

fn what(call: &ToolCall) -> What {
    let head = call.title.split(": ").next().unwrap_or_default().trim();
    match &call.card {
        Some(ToolCard::Mcp(McpCard::Call { server, mcp_name, .. })) => {
            let name = if head.starts_with("mcp__") { head.to_string() } else { mcp_tool_name(server, mcp_name) };
            return What::Call { server: server.clone(), mcp_name: mcp_name.clone(), name };
        }
        Some(ToolCard::Mcp(McpCard::Search { query, .. })) => {
            return What::Search { query: Some(query.clone()).filter(|query| !query.is_empty()) };
        }
        _ => {}
    }
    if tool_is(call, "mcp_search") {
        return What::Search {
            query: call.title.split_once(": ").map(|(_, query)| query.trim().to_string()).filter(|query| !query.is_empty()),
        };
    }
    if tool_is(call, "mcp_describe") {
        return What::Describe;
    }
    // Without a card (a call from before dove kept one): the server's name
    // is the name's first part, as most are.
    let rest = head.trim_start_matches("mcp__");
    let (server, tool) = rest.split_once('_').unwrap_or((rest, rest));
    What::Call { server: server.to_string(), mcp_name: tool.to_string(), name: head.to_string() }
}

/// A folded server's note: "create issue 3 times", "3 tools".
fn fold_note(tools: &[String], calls: usize) -> String {
    match tools {
        [one] => format!("{} {}", tool_words(one), times(calls)),
        _ => format!("{} tools", tools.len()),
    }
}

/// "once", "3 times".
fn times(n: usize) -> String {
    if n == 1 { "once".to_string() } else { format!("{n} times") }
}

/// The tool the agent called after the lookup at `item`, in dove's tool
/// list: its next MCP call before your next message.
fn picked(items: &[Item], item: usize) -> Option<String> {
    for next in items.iter().skip(item + 1) {
        match next {
            Item::User { .. } => return None,
            Item::Tool(call) if Mcp.claims(call) => {
                if let What::Call { name, .. } = what(call) {
                    return Some(name);
                }
            }
            _ => {}
        }
    }
    None
}

/// What came back, in a line: the result's first content line (skipping
/// dove's code-fence wrapper around structured JSON), or why it failed
/// (without the "MCP tool `x` on `y`: " every failure starts with), at
/// most [`RESULT_CHARS`] characters.
fn result(output: &str, failed: bool) -> Option<String> {
    let preview = if failed {
        let line = output.lines().map(str::trim).find(|line| !line.is_empty())?;
        line.strip_prefix("MCP tool `").and_then(|rest| rest.split_once("`: ")).map_or(line, |(_, why)| why).to_owned()
    } else {
        preview_content(output)?
    };
    let mut chars = preview.chars();
    let first = chars.next()?;
    let first: String = if failed { first.to_uppercase().collect() } else { first.to_string() };
    let mut out: String = first.chars().chain(chars.by_ref().take(RESULT_CHARS - 1)).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    Some(out)
}

/// First readable line of a tool's output: unwraps a leading ```` ```json ````
/// (or plain code) fence and pulls a human-readable string or key/value line
/// from structured JSON instead of showing ```` ```json ```` or `{`.
fn preview_content(output: &str) -> Option<String> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = if trimmed.starts_with("```") {
        let after_open = trimmed.split_once('\n').map_or("", |(_, rest)| rest);
        after_open.rsplit_once("\n```").map_or(after_open, |(inner, _)| inner).trim()
    } else {
        trimmed
    };
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(line) = json_preview(&value)
    {
        return Some(line);
    }
    body.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with("```")).map(str::to_owned)
}

fn json_preview(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => text.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_owned),
        serde_json::Value::Object(map) => {
            for key in ["content", "text", "message", "summary", "result", "output", "body", "value"] {
                if let Some(found) = map.get(key).and_then(json_preview) {
                    return Some(found);
                }
            }
            let compact = serde_json::to_string(value).ok()?;
            (!compact.is_empty()).then_some(compact)
        }
        serde_json::Value::Array(items) => items.first().and_then(json_preview).or_else(|| serde_json::to_string(value).ok()),
        other => Some(other.to_string()),
    }
}

/// Where a result names something to look at (an issue "#482", a link),
/// by byte range.
fn reference(line: &str) -> Option<std::ops::Range<usize>> {
    let mut at = 0;
    for word in line.split(' ') {
        let token = word.trim_end_matches(['.', ',', ';', ')']);
        let issue = token.strip_prefix('#').is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()));
        if issue || token.starts_with("https://") || token.starts_with("http://") {
            return Some(at..at + token.len());
        }
        at += word.len() + 1;
    }
    None
}

/// An opened call: its arguments, what came back, its code name.
fn call_view(call: &ToolCall, step: &Step, name: &str, body: &Body) -> AnyElement {
    let t = body.t;
    let arguments = match &call.card {
        Some(ToolCard::Mcp(McpCard::Call { arguments, .. })) => arguments.as_slice(),
        _ => &[],
    };
    let failed = matches!(step.end, End::Failed(_));
    let came_back = matches!(step.end, End::Took(_)) || failed;
    let back = if came_back { result(&call.output, failed) } else { None };
    let signs_in = failed && call.output.contains("needs sign-in");
    v_flex()
        .w_full()
        .pl(px(body.indent))
        .gap(px(5.))
        .children(arguments.iter().map(|argument| {
            let value: String = if argument.value.chars().count() > VALUE_CHARS {
                argument.value.chars().take(VALUE_CHARS).chain(['…']).collect()
            } else {
                argument.value.clone()
            };
            h_flex()
                .w_full()
                .items_start()
                .gap(px(8.))
                .child(
                    div()
                        .flex_none()
                        .w(px(52.))
                        .truncate()
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(argument.name.clone())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(t.text)
                        .child(SharedString::from(value)),
                )
        }))
        .children(back.map(|line| result_line(line, failed, t)))
        .when(signs_in, |this| this.child(settings_link(body.at.id("mcp-settings"), t)))
        .child(
            div()
                .font_family(t.mono_font.clone())
                .text_size(px(10.5))
                .line_height(px(14.))
                .text_color(t.text_faint)
                .child(SharedString::from(name.to_string())),
        )
        .into_any_element()
}

/// "↳ Created #482": what came back, its reference in blue; a failure in
/// red.
fn result_line(line: String, failed: bool, t: &Tokens) -> Div {
    let color = if failed { t.red } else { t.text_secondary };
    let text = match reference(&line).filter(|_| !failed) {
        Some(range) => {
            let highlights = vec![(range, HighlightStyle { color: Some(t.blue), ..Default::default() })];
            StyledText::new(SharedString::from(line)).with_highlights(highlights).into_any_element()
        }
        None => SharedString::from(line).into_any_element(),
    };
    h_flex()
        .w_full()
        .items_start()
        .gap(px(6.))
        .child(Icon::new(IconName::CornerDownRight).size(px(15.)).text_color(t.text_muted))
        .child(div().flex_1().min_w_0().text_size(px(11.5)).line_height(px(15.)).text_color(color).child(text))
}

/// "Open Settings › MCP", a link.
pub(super) fn settings_link(id: SharedString, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .control(accesskit::Role::Link, "Open Settings › MCP", t)
        .flex_none()
        .rounded(px(3.))
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(t.blue)
        .cursor_pointer()
        .hover(|this| this.underline())
        .child("Open Settings › MCP")
        .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::OpenMcpSettings), cx))
}

/// An opened lookup: the tools it found, the one the agent picked checked.
fn hits_view(hits: &[dove_agents::McpHit], picked: Option<&str>, body: &Body) -> AnyElement {
    let t = body.t;
    let more = hits.len().saturating_sub(HITS);
    v_flex()
        .w_full()
        .pl(px(body.indent))
        .gap(px(5.))
        .when(hits.is_empty(), |this| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child("No tool matched")))
        .children(hits.iter().take(HITS).map(|hit| {
            let chosen = picked == Some(hit.name.as_str());
            h_flex()
                .w_full()
                .h(px(14.))
                .gap(px(7.))
                .text_size(px(11.5))
                .child(
                    div()
                        .flex_none()
                        .w(px(15.))
                        .flex()
                        .justify_center()
                        .when(chosen, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))),
                )
                .child(
                    div()
                        .flex_none()
                        .when(chosen, |this| this.font_weight(FontWeight::MEDIUM))
                        .text_color(if chosen { t.text } else { t.text_secondary })
                        .child(SharedString::from(server_title(&hit.server))),
                )
                .child(div().min_w_0().truncate().text_color(t.text_muted).child(SharedString::from(tool_words(&hit.mcp_name))))
        }))
        .when(more > 0, |this| {
            this.child(div().pl(px(22.)).text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(format!("and {more} more"))))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agents::{McpArgument, ToolKind, ToolStatus};

    use super::*;

    fn call(title: &str, card: Option<McpCard>) -> ToolCall {
        ToolCall {
            id: title.into(),
            kind: ToolKind::Other,
            title: title.into(),
            status: ToolStatus::Done,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: card.map(ToolCard::Mcp),
            input: None,
            exit: None,
        }
    }

    fn github(tool: &str) -> McpCard {
        McpCard::Call {
            server: "github".into(),
            mcp_name: tool.into(),
            arguments: vec![McpArgument { name: "repo".into(), value: "doveide/dove".into() }],
            signed_in: false,
        }
    }

    #[test]
    fn a_call_reads_by_its_server_and_tool() {
        let called = call("mcp__github_create_issue", Some(github("create_issue")));
        assert_eq!(
            what(&called),
            What::Call { server: "github".into(), mcp_name: "create_issue".into(), name: "mcp__github_create_issue".into() }
        );
        // Through the gateway, read back: its title is the gateway's.
        let gateway = call("mcp_call", Some(github("create_issue")));
        assert!(Mcp.claims(&gateway));
        assert_eq!(
            what(&gateway),
            What::Call { server: "github".into(), mcp_name: "create_issue".into(), name: "mcp__github_create_issue".into() }
        );
        // A server whose name has two parts keeps them with its card...
        let postgres =
            McpCard::Call { server: "postgres_dev".into(), mcp_name: "run_query".into(), arguments: Vec::new(), signed_in: false };
        assert!(
            matches!(what(&call("mcp__postgres_dev_run_query: select 1", Some(postgres))), What::Call { server, .. } if server == "postgres_dev")
        );
        // ...and without one, the name's first part is the best guess.
        assert_eq!(
            what(&call("mcp__linear_create_issue", None)),
            What::Call { server: "linear".into(), mcp_name: "create_issue".into(), name: "mcp__linear_create_issue".into() }
        );
    }

    #[test]
    fn lookups_say_what_they_looked_for() {
        assert_eq!(what(&call("mcp_search: create issue", None)), What::Search { query: Some("create issue".into()) });
        assert_eq!(
            what(&call("mcp_search", Some(McpCard::Search { query: String::new(), hits: Vec::new() }))),
            What::Search { query: None }
        );
        assert_eq!(what(&call("mcp_describe", None)), What::Describe);
        assert!(!Mcp.claims(&call("mcp_call", None)), "a bare gateway call names nothing");
    }

    #[test]
    fn the_picked_tool_is_the_next_mcp_call_before_your_next_message() {
        let user = Item::User { id: "u".into(), text: "go on".into(), attachments: Vec::new() };
        let items = vec![
            Item::Tool(call("mcp_search: create issue", None)),
            Item::Tool(call("read: a.rs", None)),
            Item::Tool(call("mcp__github_create_issue", Some(github("create_issue")))),
        ];
        assert_eq!(picked(&items, 0).as_deref(), Some("mcp__github_create_issue"));
        let items = vec![items[0].clone(), user, items[2].clone()];
        assert_eq!(picked(&items, 0), None);
    }

    #[test]
    fn a_result_is_its_first_line_and_a_failure_its_reason() {
        assert_eq!(result("\n  Created #482\nhttps://github.com/x/y/issues/482", false).as_deref(), Some("Created #482"));
        assert_eq!(
            result("MCP tool `create_issue` on `linear`: the server needs sign-in (Settings › MCP)", true).as_deref(),
            Some("The server needs sign-in (Settings › MCP)")
        );
        assert_eq!(result("  \n", false), None);
        let long = result(&"word ".repeat(100), false).unwrap();
        assert_eq!((long.chars().count(), long.ends_with('…')), (RESULT_CHARS + 1, true));
        assert_eq!(reference("Created #482").map(|range| &"Created #482"[range]), Some("#482"));
        assert_eq!(reference("See https://x.dev/a.").map(|range| &"See https://x.dev/a."[range]), Some("https://x.dev/a"));
        assert_eq!(reference("Created issue 482 (#x)"), None);
        // Structured JSON wrapped in a ```json fence previews its content, not "```json".
        assert_eq!(result("```json\n{\n  \"content\": \"pub fn main() {}\"\n}\n```", false).as_deref(), Some("pub fn main() {}"));
        assert_eq!(result("```json\n{\n  \"total\": 12\n}\n```", false).as_deref(), Some(r#"{"total":12}"#));
    }

    #[test]
    fn a_folded_server_says_its_tool_or_how_many() {
        assert_eq!(fold_note(&["create_issue".into()], 3), "create issue 3 times");
        assert_eq!(fold_note(&["create_issue".into(), "add_label".into()], 3), "2 tools");
        let calls = [
            call("mcp__github_create_issue", Some(github("create_issue"))),
            call("mcp__linear_create_issue", None),
            call("mcp__github_add_label", Some(github("add_label"))),
        ];
        let refs: Vec<&ToolCall> = calls.iter().collect();
        assert_eq!(Mcp.tally(&refs).as_deref(), Some("used GitHub and Linear"));
        assert_eq!(Mcp.tally(&[&call("mcp_search: x", None)]).as_deref(), Some("looked for a tool"));
    }
}
