//! The tools sheet (flock-flow-tools.png, left): a sheet over the canvas,
//! beside the inspector, when an agent's Tools chips are clicked: "IDA
//! Agent · Tools", how many of every tool it has, a search, the built-ins as
//! checkboxes, then each MCP server of the project
//! (`dove_agents::native::mcp_tools`) with a tri-state checkbox and its
//! tools to unfold one by one, and "Add MCP server" (Settings › MCP servers).
//!
//! Grants: a whole server is `McpGrant::All`, some of its tools
//! `McpGrant::Only`, none drops the server; `McpGrants::All` shows every
//! server on and is spelled out per server when one is turned off.

use std::collections::{BTreeMap, BTreeSet};

use dove_agents::native::{McpServerTools, McpToolInfo};
use dove_flow::model::{AgentNode, Builtin, McpGrant, McpGrants, NodeId, ToolGrants};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, input::Input, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    geometry,
    inspector::{Inspector, InspectorEvent, Mcp, SHEET_PAD, SMALL, TEXT, dashed_row, faint, field_box, note, sheet_header},
};
use crate::theme::Tokens;

/// The built-in grants with their glyphs and hints, as the sheet lists them.
pub const BUILTINS: [(Builtin, &str, IconName, &str); 6] = [
    (Builtin::Terminal, "Terminal", IconName::Terminal, "run commands in the repo"),
    (Builtin::EditFiles, "Edit files", IconName::PenLine, "change files in the repo"),
    (Builtin::Debugger, "Debugger", IconName::Bug, "the Debug panel's debugger"),
    (Builtin::Browser, "Browser", IconName::Eye, "drive a browser"),
    (Builtin::Computer, "Computer", IconName::Monitor, "use the desktop"),
    (Builtin::Web, "Web", IconName::Globe, "search + read pages"),
];

const ROW_H: f32 = 28.;
const CHECK: f32 = 16.;
/// A server's tools sit under its name; "+ N more" under theirs.
const TOOL_INDENT: f32 = 28.;
const MORE_INDENT: f32 = 56.;
/// Hints and counts end this far in from the content's right edge.
const ROW_INSET: f32 = 10.;
/// A server row's tint runs this far past the content on both sides.
const ROW_BLEED: f32 = 12.;
/// Tools a folded-open server shows before "+ N more".
const FIRST_TOOLS: usize = 3;

/// The sheet's own state; the agent it edits is `node`.
pub struct ToolsSheet {
    pub node: NodeId,
    /// Servers unfolded to their tools.
    expanded: BTreeSet<String>,
    /// Servers showing every tool (past "+ N more").
    all_shown: BTreeSet<String>,
}

impl ToolsSheet {
    pub fn new(node: NodeId) -> Self {
        ToolsSheet { node, expanded: BTreeSet::new(), all_shown: BTreeSet::new() }
    }
}

/// A checkbox's three states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tri {
    On,
    Partial,
    Off,
}

enum Grant<'a> {
    All,
    Only(&'a BTreeSet<String>),
    None,
}

fn grant<'a>(grants: &'a McpGrants, server: &str) -> Grant<'a> {
    match grants {
        McpGrants::All => Grant::All,
        McpGrants::Some(servers) => match servers.get(server) {
            Some(McpGrant::All) => Grant::All,
            Some(McpGrant::Only(tools)) => Grant::Only(tools),
            None => Grant::None,
        },
    }
}

pub fn tool_on(grants: &McpGrants, server: &str, tool: &str) -> bool {
    match grant(grants, server) {
        Grant::All => true,
        Grant::Only(tools) => tools.contains(tool),
        Grant::None => false,
    }
}

/// How many of `tools` (the server's) the agent has. Without a tool list
/// (the server isn't reachable) a listed grant counts its names.
pub fn granted_count(grants: &McpGrants, server: &str, tools: &[McpToolInfo]) -> usize {
    match grant(grants, server) {
        Grant::All => tools.len(),
        Grant::Only(granted) if tools.is_empty() => granted.len(),
        Grant::Only(granted) => tools.iter().filter(|tool| granted.contains(&tool.name)).count(),
        Grant::None => 0,
    }
}

pub fn server_state(grants: &McpGrants, server: &str, tools: &[McpToolInfo]) -> Tri {
    match grant(grants, server) {
        Grant::All => Tri::On,
        Grant::None => Tri::Off,
        Grant::Only(granted) if granted.is_empty() => Tri::Off,
        Grant::Only(granted) if !tools.is_empty() && tools.iter().all(|tool| granted.contains(&tool.name)) => Tri::On,
        Grant::Only(_) => Tri::Partial,
    }
}

/// "all 24 tools", "2 of 12 tools", "off".
pub fn server_summary(grants: &McpGrants, server: &str, tools: &[McpToolInfo]) -> String {
    let total = tools.len();
    match server_state(grants, server, tools) {
        Tri::Off => "off".to_owned(),
        Tri::On if total == 0 => "all tools".to_owned(),
        Tri::On => format!("all {total} tools"),
        Tri::Partial => {
            let on = granted_count(grants, server, tools);
            if total == 0 {
                format!("{on} tool{}", if on == 1 { "" } else { "s" })
            } else {
                format!("{on} of {total} tools")
            }
        }
    }
}

/// `McpGrants::All` spelled out per server, so one can be changed.
fn per_server<'a>(grants: &'a mut McpGrants, servers: &[String]) -> &'a mut BTreeMap<String, McpGrant> {
    if matches!(grants, McpGrants::All) {
        *grants = McpGrants::Some(servers.iter().map(|server| (server.clone(), McpGrant::All)).collect());
    }
    match grants {
        McpGrants::Some(map) => map,
        McpGrants::All => unreachable!("spelled out above"),
    }
}

/// The server's checkbox: all its tools, or (when it had all) none.
/// `servers` is every configured server.
pub fn toggle_server(grants: &mut McpGrants, server: &str, tools: &[McpToolInfo], servers: &[String]) {
    let on = server_state(grants, server, tools) == Tri::On;
    let map = per_server(grants, servers);
    if on {
        map.remove(server);
    } else {
        map.insert(server.to_owned(), McpGrant::All);
    }
}

/// One tool's checkbox: every tool is `All`, none drops the server.
pub fn toggle_tool(grants: &mut McpGrants, server: &str, tool: &str, tools: &[McpToolInfo], servers: &[String]) {
    let mut granted: BTreeSet<String> = match grant(grants, server) {
        Grant::All => tools.iter().map(|tool| tool.name.clone()).collect(),
        Grant::Only(granted) => granted.clone(),
        Grant::None => BTreeSet::new(),
    };
    if !granted.remove(tool) {
        granted.insert(tool.to_owned());
    }
    let map = per_server(grants, servers);
    if granted.is_empty() {
        map.remove(server);
    } else if !tools.is_empty() && tools.iter().all(|tool| granted.contains(&tool.name)) {
        map.insert(server.to_owned(), McpGrant::All);
    } else {
        map.insert(server.to_owned(), McpGrant::Only(granted));
    }
}

pub fn toggle_builtin(builtins: &mut BTreeSet<Builtin>, builtin: Builtin) {
    if !builtins.remove(&builtin) {
        builtins.insert(builtin);
    }
}

/// "7 of 61 tools on": the built-ins and every server's tools.
pub fn tools_on(grants: &ToolGrants, servers: &[McpServerTools]) -> (usize, usize) {
    let on = grants.builtin.len() + servers.iter().map(|server| granted_count(&grants.mcp, &server.server, &server.tools)).sum::<usize>();
    let total = BUILTINS.len() + servers.iter().map(|server| server.tools.len()).sum::<usize>();
    (on, total)
}

/// The design's checkbox: clay with a dark check, a dash when partial,
/// an outline when off.
pub(super) fn checkbox(state: Tri, t: &Tokens) -> Div {
    let check = div().flex_none().size(px(CHECK)).rounded(px(4.)).flex().items_center().justify_center();
    match state {
        Tri::On => check.bg(t.accent).child(Icon::new(IconName::Check).size(px(11.)).text_color(t.on_primary)),
        Tri::Partial => check.bg(t.accent).child(Icon::new(IconName::Minus).size(px(11.)).text_color(t.on_primary)),
        Tri::Off => check.border(px(1.5)).border_color(t.text_muted.opacity(0.5)),
    }
}

fn tri(on: bool) -> Tri {
    if on { Tri::On } else { Tri::Off }
}

fn flip_server(this: &mut Inspector, node: &NodeId, server: &str, cx: &mut Context<Inspector>) {
    let tools = this.mcp.tools(server).to_vec();
    let servers: Vec<String> = this.mcp.servers().iter().map(|known| known.server.clone()).collect();
    this.edit_agent(node, |agent| toggle_server(&mut agent.tools.mcp, server, &tools, &servers), cx);
}

fn flip_tool(this: &mut Inspector, node: &NodeId, server: &str, tool: &str, cx: &mut Context<Inspector>) {
    let tools = this.mcp.tools(server).to_vec();
    let servers: Vec<String> = this.mcp.servers().iter().map(|known| known.server.clone()).collect();
    this.edit_agent(node, |agent| toggle_tool(&mut agent.tools.mcp, server, tool, &tools, &servers), cx);
}

/// "Built in", "Your MCP servers" and its hint at the right.
fn heading(name: &'static str, hint: Option<&'static str>, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .h(px(16.))
        .gap(px(8.))
        .justify_between()
        .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(name))
        .children(hint.map(|hint| div().min_w_0().truncate().text_size(px(SMALL)).text_color(faint(t)).child(hint)))
}

/// The sheet's body for `agent` (named `name`), inside the inspector's sheet frame.
pub(super) fn render(
    this: &Inspector,
    sheet: &ToolsSheet,
    agent: &AgentNode,
    name: &str,
    t: &Tokens,
    window: &Window,
    cx: &Context<Inspector>,
) -> AnyElement {
    let node = &sheet.node;
    let query = this.tool_search.read(cx).value().trim().to_lowercase();
    let searching = !query.is_empty();
    let matches = |text: &str| !searching || text.to_lowercase().contains(&query);
    let inventory = this.mcp.servers();

    let (on, total) = tools_on(&agent.tools, inventory);
    let count = match &this.mcp {
        Mcp::Ready(_) => format!("{on} of {total} tools on"),
        Mcp::Idle | Mcp::Loading => format!("{on} on · reading your MCP servers…"),
        Mcp::Failed(_) => format!("{on} on"),
    };
    let header = sheet_header(this, "tools-back", format!("{name} · Tools"), count, t, cx);

    let search_focused = this.tool_search.read(cx).focus_handle(cx).is_focused(window);
    let search = field_box(32., search_focused, t)
        .w_full()
        .mt(px(18.))
        .pl(px(11.))
        .gap(px(9.))
        .child(Icon::new(IconName::Search).size(px(13.)).text_color(t.text_muted))
        .child(div().flex_1().min_w_0().child(Input::new(&this.tool_search).appearance(false).px_0().py_0().text_size(px(TEXT))));

    // Built in.
    let builtins: Vec<AnyElement> = BUILTINS
        .iter()
        .enumerate()
        .filter(|(_, (_, name, _, _))| matches(name))
        .map(|(ix, &(builtin, name, icon, hint))| {
            let on = agent.tools.builtin.contains(&builtin);
            let group: SharedString = format!("flow-tools-builtin-{ix}").into();
            let node = node.clone();
            let ink = if on { t.text } else { t.text_secondary };
            h_flex()
                .id(("flow-tools-builtin", ix))
                .group(group.clone())
                .w_full()
                .h(px(ROW_H))
                .pr(px(ROW_INSET))
                .gap(px(10.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.edit_agent(&node, |agent| toggle_builtin(&mut agent.tools.builtin, builtin), cx)
                }))
                .child(checkbox(tri(on), t))
                .child(Icon::new(icon).size(px(14.)).text_color(ink))
                .child(div().flex_1().min_w_0().truncate().text_size(px(TEXT)).text_color(ink).child(name))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(SMALL))
                        .text_color(faint(t))
                        // The design shows the hint of what is on; the rest on hover.
                        .when(!on, |hint| hint.opacity(0.).group_hover(group, |style| style.opacity(1.)))
                        .child(hint),
                )
                .into_any_element()
        })
        .collect();

    // Your MCP servers: the project's, then granted ones it doesn't have.
    let mut servers: Vec<(&str, &[McpToolInfo], Option<&str>)> =
        inventory.iter().map(|server| (server.server.as_str(), server.tools.as_slice(), server.error.as_deref())).collect();
    if let McpGrants::Some(granted) = &agent.tools.mcp {
        for server in granted.keys() {
            if !servers.iter().any(|(known, ..)| *known == server.as_str()) {
                servers.push((server.as_str(), &[], Some("not set up for this project")));
            }
        }
    }
    let mut server_rows: Vec<AnyElement> = Vec::new();
    for (ix, &(server, tools, error)) in servers.iter().enumerate() {
        let tool_hit = searching && tools.iter().any(|tool| matches(&tool.name));
        if !matches(server) && !tool_hit {
            continue;
        }
        let state = server_state(&agent.tools.mcp, server, tools);
        let expanded = sheet.expanded.contains(server) || tool_hit;
        let summary = if tools.is_empty() && error.is_some() && state == Tri::Off {
            "unavailable".to_owned()
        } else {
            server_summary(&agent.tools.mcp, server, tools)
        };
        let row_bg = t.hover_bg.opacity(0.4);
        let check_node = node.clone();
        let check_server = server.to_owned();
        let fold_server = server.to_owned();
        server_rows.push(
            h_flex()
                .id(("flow-tools-server", ix))
                .h(px(ROW_H))
                .mx(px(-ROW_BLEED))
                .pl(px(ROW_BLEED))
                .pr(px(ROW_BLEED + ROW_INSET))
                .gap(px(10.))
                .rounded(px(8.))
                .cursor_pointer()
                .when(expanded, |row| row.bg(row_bg))
                .hover(move |style| style.bg(row_bg))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(sheet) = this.tools.as_mut()
                        && !sheet.expanded.remove(&fold_server)
                    {
                        sheet.expanded.insert(fold_server.clone());
                    }
                    cx.notify();
                }))
                .child(div().id(("flow-tools-server-check", ix)).flex_none().child(checkbox(state, t)).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        flip_server(this, &check_node, &check_server, cx);
                    },
                )))
                .child(Icon::new(IconName::Plug).size(px(14.)).text_color(t.flow.data))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(TEXT))
                        .text_color(if state == Tri::Off { t.text_secondary } else { t.text })
                        .child(geometry::title_case(server)),
                )
                .child(div().flex_none().text_size(px(SMALL)).text_color(faint(t)).child(summary))
                .child(this.probe(format!("server:{server}")))
                .into_any_element(),
        );
        if !expanded {
            continue;
        }
        let shown: Vec<&McpToolInfo> = tools.iter().filter(|tool| !searching || matches(&tool.name) || matches(server)).collect();
        let limit = if searching || sheet.all_shown.contains(server) { usize::MAX } else { FIRST_TOOLS };
        for (j, tool) in shown.iter().take(limit).enumerate() {
            let on = tool_on(&agent.tools.mcp, server, &tool.name);
            let tool_node = node.clone();
            let tool_server = server.to_owned();
            let tool_name = tool.name.clone();
            server_rows.push(
                h_flex()
                    .id(("flow-tools-tool", ix * 4096 + j))
                    .w_full()
                    .h(px(ROW_H))
                    .pl(px(TOOL_INDENT))
                    .pr(px(ROW_INSET))
                    .gap(px(10.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| flip_tool(this, &tool_node, &tool_server, &tool_name, cx)))
                    .child(checkbox(tri(on), t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(TEXT))
                            .text_color(if on { t.text } else { t.text_secondary })
                            .child(tool.name.clone()),
                    )
                    .into_any_element(),
            );
        }
        if shown.len() > limit {
            let more_server = server.to_owned();
            let muted = t.text_secondary;
            server_rows.push(
                div()
                    .id(("flow-tools-more", ix))
                    .h(px(26.))
                    .pl(px(MORE_INDENT))
                    .flex()
                    .items_center()
                    .text_size(px(SMALL))
                    .text_color(t.text_muted)
                    .cursor_pointer()
                    .hover(move |style| style.text_color(muted))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(sheet) = this.tools.as_mut() {
                            sheet.all_shown.insert(more_server.clone());
                        }
                        cx.notify();
                    }))
                    .child(format!("+ {} more", shown.len() - limit))
                    .into_any_element(),
            );
        }
        if tools.is_empty() {
            server_rows.push(
                div()
                    .pl(px(TOOL_INDENT))
                    .pb(px(4.))
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(faint(t))
                    .child(error.unwrap_or("No tools").to_owned())
                    .into_any_element(),
            );
        }
    }
    let status = match &this.mcp {
        Mcp::Idle | Mcp::Loading => Some(note("Reading your MCP servers…", t)),
        Mcp::Failed(err) => Some(note(err.clone(), t)),
        Mcp::Ready(_) if servers.is_empty() => Some(note("No MCP servers set up yet.", t)),
        Mcp::Ready(_) if server_rows.is_empty() => Some(note("No server or tool by that name.", t)),
        Mcp::Ready(_) => None,
    };

    v_flex()
        .id("flow-tools-sheet")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(SHEET_PAD))
        .pt(px(18.))
        .pb(px(SHEET_PAD))
        .child(header)
        .child(search)
        .child(heading("Built in", None, t).mt(px(15.)))
        .child(v_flex().w_full().mt(px(3.)).children(builtins))
        .child(heading("Your MCP servers", Some("from Settings › MCP servers"), t).mt(px(11.)))
        .child(v_flex().w_full().mt(px(3.)).children(server_rows).children(status))
        .child(
            dashed_row("flow-tools-add-server", "Add MCP server", "opens Settings › MCP servers", t)
                .mt(px(10.))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(InspectorEvent::OpenMcpSettings))),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn tools(names: &[&str]) -> Vec<McpToolInfo> {
        names.iter().map(|name| McpToolInfo { name: (*name).to_owned(), description: String::new(), schema: None }).collect()
    }

    fn servers() -> Vec<String> {
        vec!["github".to_owned(), "ida".to_owned(), "slack".to_owned()]
    }

    #[test]
    fn a_server_is_on_partial_or_off() {
        let slack = tools(&["post_message", "add_reaction", "search_messages"]);
        let mut grants = McpGrants::default();
        assert_eq!(server_state(&grants, "slack", &slack), Tri::Off);
        assert_eq!(server_summary(&grants, "slack", &slack), "off");
        toggle_tool(&mut grants, "slack", "post_message", &slack, &servers());
        toggle_tool(&mut grants, "slack", "add_reaction", &slack, &servers());
        assert_eq!(server_state(&grants, "slack", &slack), Tri::Partial);
        assert_eq!(server_summary(&grants, "slack", &slack), "2 of 3 tools");
        toggle_tool(&mut grants, "slack", "search_messages", &slack, &servers());
        assert_eq!(grants, McpGrants::Some(BTreeMap::from([("slack".to_owned(), McpGrant::All)])), "every tool is All");
        assert_eq!(server_summary(&grants, "slack", &slack), "all 3 tools");
    }

    #[test]
    fn the_server_checkbox_grants_all_then_none() {
        let ida = tools(&["decompile", "rename"]);
        let mut grants = McpGrants::default();
        toggle_server(&mut grants, "ida", &ida, &servers());
        assert_eq!(server_state(&grants, "ida", &ida), Tri::On);
        toggle_server(&mut grants, "ida", &ida, &servers());
        assert_eq!(grants, McpGrants::default(), "none drops the server");
        // Partial goes to all.
        toggle_tool(&mut grants, "ida", "rename", &ida, &servers());
        toggle_server(&mut grants, "ida", &ida, &servers());
        assert_eq!(server_state(&grants, "ida", &ida), Tri::On);
        // The last tool off drops the server.
        toggle_tool(&mut grants, "ida", "rename", &ida, &servers());
        toggle_tool(&mut grants, "ida", "decompile", &ida, &servers());
        assert_eq!(grants, McpGrants::default());
    }

    #[test]
    fn all_servers_is_spelled_out_when_one_changes() {
        let slack = tools(&["post_message", "add_reaction"]);
        let mut grants = McpGrants::All;
        assert_eq!(server_state(&grants, "github", &[]), Tri::On);
        toggle_tool(&mut grants, "slack", "add_reaction", &slack, &servers());
        let McpGrants::Some(map) = &grants else { panic!("spelled out") };
        assert_eq!(map.get("github"), Some(&McpGrant::All));
        assert_eq!(map.get("ida"), Some(&McpGrant::All));
        assert_eq!(map.get("slack"), Some(&McpGrant::Only(BTreeSet::from(["post_message".to_owned()]))));
        let mut grants = McpGrants::All;
        toggle_server(&mut grants, "ida", &[], &servers());
        assert_eq!(server_state(&grants, "ida", &[]), Tri::Off);
        assert_eq!(server_state(&grants, "github", &[]), Tri::On);
    }

    #[test]
    fn counts_every_tool_on() {
        let inventory = vec![
            McpServerTools { server: "ida".into(), tools: tools(&["a", "b", "c", "d"]), error: None },
            McpServerTools { server: "slack".into(), tools: tools(&["post_message", "add_reaction", "search_messages"]), error: None },
            McpServerTools { server: "github".into(), tools: tools(&["x", "y"]), error: None },
        ];
        let mut grants = ToolGrants::default();
        grants.builtin.insert(Builtin::Terminal);
        grants.builtin.insert(Builtin::Web);
        toggle_server(&mut grants.mcp, "ida", &inventory[0].tools, &servers());
        toggle_tool(&mut grants.mcp, "slack", "post_message", &inventory[1].tools, &servers());
        // 2 built-ins + 4 IDA + 1 Slack, of 6 + 4 + 3 + 2.
        assert_eq!(tools_on(&grants, &inventory), (7, 15));
        assert_eq!(tools_on(&ToolGrants { mcp: McpGrants::All, ..ToolGrants::default() }, &inventory), (9, 15));
    }

    #[test]
    fn a_listed_grant_without_a_tool_list_counts_its_names() {
        let grants = McpGrants::Some(BTreeMap::from([("ida".to_owned(), McpGrant::Only(BTreeSet::from(["rename".to_owned()])))]));
        assert_eq!(granted_count(&grants, "ida", &[]), 1);
        assert_eq!(server_state(&grants, "ida", &[]), Tri::Partial);
        assert_eq!(server_summary(&grants, "ida", &[]), "1 tool");
    }
}
