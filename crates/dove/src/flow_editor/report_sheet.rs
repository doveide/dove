//! Report to you (flock-flow-tools.png, right): a sheet over the canvas,
//! beside the inspector, while a Report node is selected. The chat card
//! (always on), a card per destination (any MCP tool that can post: its
//! toggle, its own condition, the channel it posts to and Summary / Full
//! report), Slack, Linear and GitHub suggested when the project has them,
//! "Add a destination" listing every MCP tool, and When to report.

use dove_agents::native::McpToolInfo;
use dove_flow::model::{Destination, NodeId, NodeKind, ReportContent, ReportNode, ReportWhen};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, input::Input, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value as Json};

use super::{
    geometry,
    inspector::{
        Inspector, InspectorEvent, Mcp, Menu, MenuItem, SHEET_PAD, SMALL, TEXT, dashed_row, faint, field_box, json_text, label, note,
        segmented, segmented_on, sheet_header, switch, tile,
    },
};
use crate::theme::Tokens;

const TILE: f32 = 30.;
const CARD_PAD: f32 = 14.;
const CARD_GAP: f32 = 11.;
/// A card's second row starts under its title: the tile and its gap.
const CARD_INDENT: f32 = TILE + 12.;
const CHANNEL_W: f32 = 180.;
const CONTENT_W: f32 = 200.;
const CONTROL_H: f32 = 32.;
const ADD_LIST_MAX_H: f32 = 240.;

/// Servers suggested as destinations when the project has them, with what they'd do.
const SUGGESTED: [(&str, &str, Option<ReportWhen>); 3] = [
    ("slack", "post the result to a channel", None),
    ("linear", "create an issue when the flow fails", Some(ReportWhen::OnFailure)),
    ("github", "comment on the PR the flow worked on", None),
];

/// Tools that post, best first.
const POSTING: [&str; 6] = ["post_message", "send_message", "create_issue", "add_issue_comment", "create_comment", "comment"];
/// Arguments the report itself fills (the text), not the field.
const CONTENT_ARGS: [&str; 9] = ["text", "body", "content", "message", "markdown", "description", "title", "blocks", "summary"];
/// A destination's own condition, as its menu offers it.
const WHENS: [(Option<ReportWhen>, &str); 4] = [
    (None, "Same as the report"),
    (Some(ReportWhen::Always), "Always"),
    (Some(ReportWhen::OnFailure), "Only on failure"),
    (Some(ReportWhen::OnSuccess), "Only on success"),
];

/// The tool a suggested destination posts with.
pub fn posting_tool(tools: &[McpToolInfo]) -> Option<String> {
    POSTING
        .iter()
        .find(|name| tools.iter().any(|tool| tool.name == **name))
        .map(|name| (*name).to_owned())
        .or_else(|| {
            tools
                .iter()
                .find(|tool| ["post", "send", "create", "comment"].iter().any(|verb| tool.name.contains(verb)))
                .or_else(|| tools.first())
                .map(|tool| tool.name.clone())
        })
}

/// The argument a destination's field edits: `channel`, else the first
/// (required, then any) string argument the report doesn't fill itself.
pub fn arg_key(dest: &Destination, tool: Option<&McpToolInfo>) -> String {
    let fills = |key: &str| CONTENT_ARGS.contains(&key);
    if dest.args.contains_key("channel") {
        return "channel".to_owned();
    }
    let schema = tool.and_then(|tool| tool.schema.as_ref());
    let props = schema.and_then(|schema| schema.get("properties")).and_then(Json::as_object);
    let Some(props) = props else {
        return dest.args.keys().find(|key| !fills(key)).cloned().unwrap_or_else(|| "channel".to_owned());
    };
    if props.contains_key("channel") {
        return "channel".to_owned();
    }
    let is_string = |key: &str| props.get(key).and_then(|prop| prop.get("type")).and_then(Json::as_str).is_none_or(|ty| ty == "string");
    let required: Vec<&str> = schema
        .and_then(|schema| schema.get("required"))
        .and_then(Json::as_array)
        .map(|required| required.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    required
        .iter()
        .copied()
        .find(|key| !fills(key) && is_string(key))
        .or_else(|| props.keys().map(String::as_str).find(|key| !fills(key) && is_string(key)))
        .unwrap_or("channel")
        .to_owned()
}

/// The values a tool's schema allows for `key`, when it lists them.
pub fn arg_choices(tool: Option<&McpToolInfo>, key: &str) -> Vec<String> {
    tool.and_then(|tool| tool.schema.as_ref())
        .and_then(|schema| schema.get("properties"))
        .and_then(|props| props.get(key))
        .and_then(|prop| prop.get("enum"))
        .and_then(Json::as_array)
        .map(|choices| choices.iter().map(json_text).collect())
        .unwrap_or_default()
}

/// "via your Slack MCP · post_message".
pub fn via_line(dest: &Destination) -> String {
    format!("via your {} MCP · {}", geometry::title_case(&dest.server), dest.tool)
}

/// A destination's own condition as its card says it; `None` follows the report's.
pub fn when_text(when: Option<ReportWhen>) -> Option<&'static str> {
    match when? {
        ReportWhen::OnFailure => Some("when the flow fails"),
        ReportWhen::OnSuccess => Some("when the flow succeeds"),
        ReportWhen::Always => Some("every run"),
    }
}

fn edit_report(this: &Inspector, node: &NodeId, change: impl FnOnce(&mut ReportNode), cx: &mut Context<Inspector>) {
    this.edit_node(
        node,
        |kind| {
            if let NodeKind::ReportToYou(report) = kind {
                change(report);
            }
        },
        cx,
    );
}

fn edit_destination(this: &Inspector, node: &NodeId, ix: usize, change: impl FnOnce(&mut Destination), cx: &mut Context<Inspector>) {
    edit_report(
        this,
        node,
        |report| {
            if let Some(dest) = report.destinations.get_mut(ix) {
                change(dest);
            }
        },
        cx,
    );
}

fn add_destination(this: &mut Inspector, node: &NodeId, server: String, tool: String, when: Option<ReportWhen>, cx: &mut Context<Inspector>) {
    this.adding_destination = false;
    edit_report(
        this,
        node,
        |report| report.destinations.push(Destination { server, tool, args: Map::new(), content: ReportContent::Summary, enabled: true, when }),
        cx,
    );
}

fn card(t: &Tokens) -> Div {
    v_flex()
        .w_full()
        .p(px(CARD_PAD))
        .gap(px(16.))
        .rounded(px(12.))
        .bg(t.flow.node_bg)
        .border_1()
        .border_color(t.border_strong)
}

fn card_head(icon: Div, title: impl Into<SharedString>, line: impl IntoElement, right: impl IntoElement, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(12.))
        .child(icon)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(div().truncate().text_size(px(14.)).line_height(px(19.)).text_color(t.text).child(title.into()))
                .child(line),
        )
        .child(right)
}

fn card_line(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(px(TEXT)).line_height(px(18.)).text_color(t.text_muted).child(text.into())
}

fn server_tile(server: &str, t: &Tokens) -> Div {
    if server.to_lowercase().contains("github") {
        tile(IconName::Github, TILE, t.hover_bg, t.text_secondary)
    } else {
        tile(IconName::Plug, TILE, t.flow.data.opacity(0.17), t.flow.data)
    }
}

/// "via your Linear MCP · create_issue when the flow fails": the
/// condition part opens its menu (a bare chevron while it follows the report's).
fn dest_line(this: &Inspector, node: &NodeId, ix: usize, dest: &Destination, t: &Tokens, cx: &Context<Inspector>) -> Div {
    let menu = Menu::DestWhen(ix);
    let open = this.menu == Some(menu);
    let when = when_text(dest.when);
    let accent = t.text_secondary;
    let trigger = h_flex()
        .id(("flow-report-when-trigger", ix))
        .flex_none()
        .gap(px(2.))
        .cursor_pointer()
        .text_size(px(TEXT))
        .text_color(if open { accent } else { t.text_muted })
        .hover(move |style| style.text_color(accent))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_menu(menu, cx)))
        .children(when)
        .child(Icon::new(IconName::ChevronDown).size(px(11.)).text_color(faint(t)));
    let items = || -> Vec<MenuItem> {
        WHENS
            .iter()
            .map(|&(choice, name)| {
                let node = node.clone();
                MenuItem::new(name, dest.when == choice, move |this, _, cx| edit_destination(this, &node, ix, |dest| dest.when = choice, cx))
            })
            .collect()
    };
    h_flex()
        .w_full()
        .flex_wrap()
        .gap_x(px(4.))
        .child(card_line(via_line(dest), t))
        .child(div().relative().child(trigger).when(open, |anchor| anchor.child(this.popover(menu, items(), 180., 20., false, t, cx))))
}

/// The body of the Report to you sheet for `report`, inside the inspector's sheet frame.
pub(super) fn render(this: &Inspector, node: &NodeId, report: &ReportNode, t: &Tokens, window: &Window, cx: &Context<Inspector>) -> AnyElement {
    let hover = t.hover_bg;
    let mut cards: Vec<AnyElement> = vec![
        card(t)
            .child(card_head(
                tile(IconName::MessageSquare, TILE, t.flow.head_agent, t.accent),
                "Chat",
                card_line("Summary and diff in the Flock chat", t),
                switch(true, t),
                t,
            ))
            .into_any_element(),
    ];

    for (ix, dest) in report.destinations.iter().enumerate() {
        let group: SharedString = format!("flow-report-dest-{ix}").into();
        let toggle_node = node.clone();
        let remove_node = node.clone();
        let toggle = switch(dest.enabled, t).child(this.probe(format!("destination:{}", dest.server))).id(("flow-report-toggle", ix)).cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            edit_destination(this, &toggle_node, ix, |dest| dest.enabled = !dest.enabled, cx)
        }));
        let remove = div()
            .id(("flow-report-remove", ix))
            .flex_none()
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .opacity(0.)
            .group_hover(group.clone(), |style| style.opacity(1.))
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                edit_report(
                    this,
                    &remove_node,
                    |report| {
                        if ix < report.destinations.len() {
                            report.destinations.remove(ix);
                        }
                    },
                    cx,
                )
            }))
            .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted));
        let mut body = card(t).group(group).child(card_head(
            server_tile(&dest.server, t),
            geometry::title_case(&dest.server),
            dest_line(this, node, ix, dest, t, cx),
            h_flex().flex_none().gap(px(6.)).child(remove).child(toggle),
            t,
        ));
        if dest.enabled
            && let Some(state) = this.dest_inputs.get(ix)
        {
            let focused = state.read(cx).focus_handle(cx).is_focused(window);
            let content_node = node.clone();
            let content = match dest.content {
                ReportContent::Summary => 0,
                ReportContent::Full => 1,
            };
            let key = this.dest_keys.get(ix).map_or("channel", String::as_str);
            let choices = arg_choices(this.mcp.tool(&dest.server, &dest.tool), key);
            let channel_menu = Menu::Channel(ix);
            let channel_open = this.menu == Some(channel_menu);
            let channel = field_box(CONTROL_H, focused || channel_open, t)
                .w_full()
                .bg(t.flow.chip_bg)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(t.mono_font.clone())
                        .child(Input::new(state).appearance(false).px_0().py_0().text_size(px(TEXT))),
                )
                .when(!choices.is_empty(), |field| {
                    field.child(
                        div()
                            .id(("flow-report-channel-choices", ix))
                            .flex_none()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_menu(channel_menu, cx)))
                            .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted)),
                    )
                });
            let choice_items = || -> Vec<MenuItem> {
                choices
                    .iter()
                    .map(|choice| {
                        let node = node.clone();
                        let value = choice.clone();
                        let key = key.to_owned();
                        let selected = dest.args.get(&key).map(json_text).as_deref() == Some(choice.as_str());
                        MenuItem::new(choice.clone(), selected, move |this, _, cx| {
                            let value = value.clone();
                            let key = key.clone();
                            edit_destination(this, &node, ix, |dest| { dest.args.insert(key, Json::String(value)); }, cx)
                        })
                        .mono()
                    })
                    .collect()
            };
            body = body.child(
                h_flex()
                    .w_full()
                    .pl(px(CARD_INDENT))
                    .pb(px(4.))
                    .gap(px(10.))
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(CHANNEL_W))
                            .child(channel)
                            .when(channel_open, |anchor| anchor.child(this.popover(channel_menu, choice_items(), CHANNEL_W, CONTROL_H + 4., false, t, cx))),
                    )
                    .child(div().flex_none().w(px(CONTENT_W)).child(segmented_on(
                        t.flow.chip_bg,
                        "flow-report-content",
                        &["Summary", "Full report"],
                        Some(content),
                        CONTROL_H,
                        move |this, choice, cx| {
                            let content = if choice == 0 { ReportContent::Summary } else { ReportContent::Full };
                            edit_destination(this, &content_node, ix, |dest| dest.content = content, cx)
                        },
                        t,
                        cx,
                    ))),
            );
        }
        cards.push(body.into_any_element());
    }

    // Suggested: Slack, Linear, GitHub when set up and not a destination yet.
    for known in this.mcp.servers() {
        let lower = known.server.to_lowercase();
        let Some(&(_, what, when)) = SUGGESTED.iter().find(|(name, ..)| lower.contains(name)) else { continue };
        if report.destinations.iter().any(|dest| dest.server == known.server) {
            continue;
        }
        let Some(tool) = posting_tool(&known.tools) else { continue };
        let add_node = node.clone();
        let server = known.server.clone();
        let toggle = switch(false, t).child(this.probe(format!("destination:{}", known.server))).id(SharedString::from(format!("flow-report-suggest-{}", known.server))).cursor_pointer().on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| add_destination(this, &add_node, server.clone(), tool.clone(), when, cx),
        ));
        cards.push(
            card(t)
                .child(card_head(server_tile(&known.server, t), geometry::title_case(&known.server), card_line(what, t), toggle, t))
                .into_any_element(),
        );
    }

    let adding = this.adding_destination;
    cards.push(
        dashed_row("flow-report-add", "Add a destination", "any MCP tool that can post", t)
            .child(this.probe("add-destination"))
            .when(adding, |add| add.bg(hover))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.adding_destination = !this.adding_destination;
                cx.notify();
            }))
            .into_any_element(),
    );
    if adding {
        cards.push(add_list(this, node, t, cx).into_any_element());
    }

    let when = match report.when {
        ReportWhen::Always => 0,
        ReportWhen::OnFailure => 1,
        ReportWhen::OnSuccess => 2,
    };
    let when_node = node.clone();
    let pick = move |this: &mut Inspector, ix: usize, cx: &mut Context<Inspector>| {
        let when = [ReportWhen::Always, ReportWhen::OnFailure, ReportWhen::OnSuccess][ix];
        edit_report(this, &when_node, |report| report.when = when, cx);
    };
    v_flex()
        .id("flow-report-sheet")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(SHEET_PAD))
        .pt(px(18.))
        .pb(px(SHEET_PAD))
        .child(sheet_header(this, "report-back", "Report to you", "Where the flow's result goes", t, cx))
        .child(v_flex().w_full().mt(px(20.)).gap(px(CARD_GAP)).children(cards))
        .child(label("When to report", t).mt(px(24.)))
        .child(
            div()
                .mt(px(7.))
                .child(segmented("flow-report-when", &["Always", "Only on failure", "Only on success"], Some(when), CONTROL_H, pick, t, cx)),
        )
        .into_any_element()
}

/// Every MCP tool of the project, by server; a click adds it.
fn add_list(this: &Inspector, node: &NodeId, t: &Tokens, cx: &Context<Inspector>) -> Div {
    let hover = t.hover_bg;
    let list = v_flex()
        .id("flow-report-add-list")
        .w_full()
        .max_h(px(ADD_LIST_MAX_H))
        .overflow_y_scroll()
        .p(px(4.))
        .rounded(px(10.))
        .bg(t.flow.node_bg)
        .border_1()
        .border_color(t.border_strong);
    let servers = match &this.mcp {
        Mcp::Idle | Mcp::Loading => return div().w_full().child(note("Reading your MCP servers…", t)),
        Mcp::Failed(err) => return div().w_full().child(note(err.clone(), t)),
        Mcp::Ready(servers) => servers,
    };
    if servers.iter().all(|server| server.tools.is_empty()) {
        return div().w_full().child(
            div()
                .id("flow-report-add-none")
                .text_size(px(SMALL))
                .text_color(t.text_muted)
                .cursor_pointer()
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(InspectorEvent::OpenMcpSettings)))
                .child("No MCP tools yet: add a server in Settings › MCP servers."),
        );
    }
    let mut rows: Vec<AnyElement> = Vec::new();
    for (si, server) in servers.iter().enumerate() {
        if server.tools.is_empty() {
            continue;
        }
        rows.push(
            div()
                .px(px(8.))
                .pt(px(if rows.is_empty() { 2. } else { 8. }))
                .pb(px(2.))
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(geometry::title_case(&server.server))
                .into_any_element(),
        );
        for (ti, tool) in server.tools.iter().enumerate() {
            let add_node = node.clone();
            let server_name = server.server.clone();
            let tool_name = tool.name.clone();
            rows.push(
                h_flex()
                    .id(("flow-report-add-tool", si * 4096 + ti))
                    .w_full()
                    .h(px(28.))
                    .flex_none()
                    .px(px(8.))
                    .gap(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        add_destination(this, &add_node, server_name.clone(), tool_name.clone(), None, cx)
                    }))
                    .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(SMALL)).text_color(t.text).child(tool.name.clone()))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(faint(t)).child(tool.description.clone()))
                    .into_any_element(),
            );
        }
    }
    div().w_full().child(list.children(rows))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn tool(name: &str, schema: Option<Json>) -> McpToolInfo {
        McpToolInfo { name: name.to_owned(), description: String::new(), schema }
    }

    fn dest(server: &str, tool: &str) -> Destination {
        Destination {
            server: server.to_owned(),
            tool: tool.to_owned(),
            args: Map::new(),
            content: ReportContent::Summary,
            enabled: true,
            when: None,
        }
    }

    #[test]
    fn suggestions_post_with_the_posting_tool() {
        let slack = [tool("search_messages", None), tool("post_message", None), tool("add_reaction", None)];
        assert_eq!(posting_tool(&slack).as_deref(), Some("post_message"));
        let other = [tool("list_things", None), tool("create_page", None)];
        assert_eq!(posting_tool(&other).as_deref(), Some("create_page"));
        assert_eq!(posting_tool(&[]), None);
    }

    #[test]
    fn the_field_edits_the_channel_or_the_first_argument_the_report_doesnt_fill() {
        let slack = tool("post_message", Some(json!({"properties": {"channel": {"type": "string"}, "text": {"type": "string"}}})));
        assert_eq!(arg_key(&dest("slack", "post_message"), Some(&slack)), "channel");
        let linear = tool(
            "create_issue",
            Some(json!({"properties": {"title": {"type": "string"}, "teamId": {"type": "string"}, "priority": {"type": "number"}}, "required": ["title", "teamId"]})),
        );
        assert_eq!(arg_key(&dest("linear", "create_issue"), Some(&linear)), "teamId");
        assert_eq!(arg_key(&dest("slack", "post_message"), None), "channel", "without a schema");
    }

    #[test]
    fn a_destination_says_how_and_when() {
        assert_eq!(via_line(&dest("slack", "post_message")), "via your Slack MCP · post_message");
        assert_eq!(when_text(None), None, "follows the report's");
        assert_eq!(when_text(Some(ReportWhen::OnFailure)), Some("when the flow fails"));
    }

    #[test]
    fn listed_choices_come_from_the_schema() {
        let slack = tool("post_message", Some(json!({"properties": {"channel": {"type": "string", "enum": ["#eng-builds", "#general"]}}})));
        assert_eq!(arg_choices(Some(&slack), "channel"), ["#eng-builds", "#general"]);
        assert!(arg_choices(Some(&slack), "text").is_empty());
        assert!(arg_choices(None, "channel").is_empty());
    }
}
