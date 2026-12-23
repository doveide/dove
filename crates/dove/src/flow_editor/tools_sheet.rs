//! Per-tool MCP and built-in tool picker sheet for an agent node: floats beside
//! the inspector when opened from an agent's "Choose tools…" button or an MCP
//! server chip. Supports searching built-ins and MCP tools, toggling whole
//! servers (`McpGrant::All`), expanding servers to toggle individual tools
//! (`McpGrant::Only`), toggling "All MCP servers (and ones added later)"
//! (`McpGrants::All`), and opening Settings › Tools and MCP servers.

use std::collections::{BTreeMap, BTreeSet};

use dove_agents::native::{McpServerTools, McpToolInfo};
use dove_flow::model::{AgentNode, Builtin, McpGrant, McpGrants, NodeId, NodeKind, ToolGrants};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    doc::FlowDoc,
    geometry,
    inspector::{Inspector, InspectorEvent, Mcp},
    ui,
};
use crate::theme::{Tokens, tokens, with_alpha};

pub const BUILTINS: [(Builtin, &str, IconName, &str); 6] = [
    (Builtin::Terminal, "Terminal", IconName::SquareTerminal, "run commands in the repo"),
    (Builtin::EditFiles, "Edit files", IconName::Pencil, "change files in the repo"),
    (Builtin::Debugger, "Debugger", IconName::Bug, "the Run view's debugger"),
    (Builtin::Browser, "Browser", IconName::Globe, "drive a browser"),
    (Builtin::Computer, "Computer", IconName::Monitor, "use the desktop"),
    (Builtin::Web, "Web search", IconName::Search, "search + read pages"),
];

const SHEET_W: f32 = 340.;

/// Tri-state checkbox for an MCP server row.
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

pub fn server_summary(grants: &McpGrants, server: &str, tools: &[McpToolInfo]) -> String {
    let total = tools.len();
    match server_state(grants, server, tools) {
        Tri::On if total > 0 => format!("all {total}"),
        Tri::On => "all tools".to_owned(),
        Tri::Off => "off".to_owned(),
        Tri::Partial => {
            let count = granted_count(grants, server, tools);
            if total > 0 { format!("{count} of {total}") } else { format!("{count} selected") }
        }
    }
}

/// Spell out `McpGrants::All` into explicit per-server `McpGrant::All` entries before modifying one server.
fn expand_all(grants: &McpGrants, all_servers: &[String]) -> BTreeMap<String, McpGrant> {
    match grants {
        McpGrants::All => all_servers.iter().map(|name| (name.clone(), McpGrant::All)).collect(),
        McpGrants::Some(map) => map.clone(),
    }
}

/// Toggle an entire MCP server on (`McpGrant::All`) or off (removed).
pub fn toggle_server(grants: &mut ToolGrants, server: &str, tools: &[McpToolInfo], all_servers: &[String]) {
    let mut map = expand_all(&grants.mcp, all_servers);
    if server_state(&grants.mcp, server, tools) == Tri::On {
        map.remove(server);
    } else {
        map.insert(server.to_owned(), McpGrant::All);
    }
    grants.mcp = McpGrants::Some(map);
}

/// Toggle one individual MCP tool on `server`, promoting to `McpGrant::All` when every tool is enabled
/// and removing the server entry when none remain.
pub fn toggle_tool(grants: &mut ToolGrants, server: &str, tool: &str, all_tools: &[McpToolInfo], all_servers: &[String]) {
    let mut map = expand_all(&grants.mcp, all_servers);
    let mut set: BTreeSet<String> = match map.get(server) {
        Some(McpGrant::All) => all_tools.iter().map(|info| info.name.clone()).collect(),
        Some(McpGrant::Only(existing)) => existing.clone(),
        None => BTreeSet::new(),
    };
    if !set.remove(tool) {
        set.insert(tool.to_owned());
    }
    if set.is_empty() {
        map.remove(server);
    } else if !all_tools.is_empty() && all_tools.iter().all(|info| set.contains(&info.name)) {
        map.insert(server.to_owned(), McpGrant::All);
    } else {
        map.insert(server.to_owned(), McpGrant::Only(set));
    }
    grants.mcp = McpGrants::Some(map);
}

/// State of the floating tools picker sheet owned by [`Inspector`].
pub struct ToolsSheet {
    pub node: NodeId,
    pub search: Entity<InputState>,
    pub expanded: BTreeSet<String>,
    _subscription: Subscription,
}

impl ToolsSheet {
    pub fn new(node: NodeId, expand: Option<String>, window: &mut Window, cx: &mut Context<Inspector>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter tools…"));
        let sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut expanded = BTreeSet::new();
        if let Some(server) = expand {
            expanded.insert(server);
        }
        Self { node, search, expanded, _subscription: sub }
    }
}

fn checkbox(state: Tri, t: &Tokens) -> Div {
    let filled = state != Tri::Off;
    div()
        .flex_none()
        .size(px(15.))
        .rounded(px(4.))
        .border_1()
        .border_color(if filled { t.accent } else { t.surface_step(0.2) })
        .bg(if filled { with_alpha(t.accent, 0x2a) } else { transparent_black() })
        .flex()
        .items_center()
        .justify_center()
        .children(match state {
            Tri::On => Some(Icon::new(IconName::Check).size(px(11.)).text_color(t.accent)),
            Tri::Partial => Some(Icon::new(IconName::Minus).size(px(11.)).text_color(t.accent)),
            Tri::Off => None,
        })
}

fn edit_tools(doc: &WeakEntity<FlowDoc>, node: &NodeId, f: impl FnOnce(&mut ToolGrants) + 'static, cx: &mut App) {
    let _ = doc.update(cx, |doc, cx| {
        doc.update_node(
            node,
            None,
            |kind| {
                if let NodeKind::Agent(agent) | NodeKind::TeamLead(agent) = kind {
                    f(&mut agent.tools);
                }
            },
            cx,
        )
    });
}

pub fn render(
    sheet: &ToolsSheet,
    agent: &AgentNode,
    node_name: &str,
    mcp: &Mcp,
    doc: WeakEntity<FlowDoc>,
    cx: &mut Context<Inspector>,
) -> AnyElement {
    let t = tokens(cx);
    let query = sheet.search.read(cx).value().trim().to_lowercase();
    let node_id = sheet.node.clone();

    // Collect every known server: live MCP tools list + AgentStore servers + any server already granted on the agent.
    let mut server_list: Vec<McpServerTools> = mcp.servers().to_vec();
    for known in crate::agents::AgentStore::read_global(cx).mcp_servers() {
        let name = known.name.to_string();
        if !server_list.iter().any(|s| s.server == name) {
            server_list.push(McpServerTools { server: name, tools: Vec::new(), error: None });
        }
    }
    if let McpGrants::Some(granted) = &agent.tools.mcp {
        for name in granted.keys() {
            if !server_list.iter().any(|s| s.server == *name) {
                server_list.push(McpServerTools { server: name.clone(), tools: Vec::new(), error: None });
            }
        }
    }
    let all_server_names: Vec<String> = server_list.iter().map(|s| s.server.clone()).collect();

    let mut list = v_flex().w_full().gap(px(2.)).px(px(10.)).py(px(8.));

    // Built-in tools.
    let builtins: Vec<_> = BUILTINS
        .iter()
        .filter(|(_, label, _, desc)| query.is_empty() || label.to_lowercase().contains(&query) || desc.to_lowercase().contains(&query))
        .collect();
    if !builtins.is_empty() {
        list = list.child(div().px(px(4.)).pt(px(2.)).pb(px(4.)).child(ui::caps("BUILT IN", &t)));
        for (ix, &&(builtin, label, icon, desc)) in builtins.iter().enumerate() {
            let on = agent.tools.builtin.contains(&builtin);
            let doc = doc.clone();
            let node = node_id.clone();
            let hover = t.hover_bg;
            list = list.child(
                h_flex()
                    .id(("flow-tools-builtin", ix))
                    .w_full()
                    .h(px(28.))
                    .px(px(6.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(move |_, _, cx| {
                        edit_tools(
                            &doc,
                            &node,
                            move |tools| {
                                if !tools.builtin.remove(&builtin) {
                                    tools.builtin.insert(builtin);
                                }
                            },
                            cx,
                        );
                    })
                    .child(checkbox(if on { Tri::On } else { Tri::Off }, &t))
                    .child(Icon::new(icon).size(px(13.)).text_color(t.text_secondary))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                    .child(div().flex_1().min_w_0().truncate().text_right().text_size(px(11.)).text_color(t.text_muted).child(desc)),
            );
        }
    }

    // MCP servers & per-tool rows.
    list = list.child(div().px(px(4.)).pt(px(10.)).pb(px(4.)).child(ui::caps("MCP SERVERS", &t)));
    if query.is_empty() {
        let all_on = matches!(agent.tools.mcp, McpGrants::All);
        let doc = doc.clone();
        let node = node_id.clone();
        let hover = t.hover_bg;
        list = list.child(
            h_flex()
                .id("flow-tools-mcp-all")
                .w_full()
                .h(px(28.))
                .px(px(6.))
                .gap(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, _, cx| {
                    edit_tools(
                        &doc,
                        &node,
                        move |tools| {
                            tools.mcp = if all_on { McpGrants::Some(BTreeMap::new()) } else { McpGrants::All };
                        },
                        cx,
                    );
                })
                .child(checkbox(if all_on { Tri::On } else { Tri::Off }, &t))
                .child(div().text_size(px(12.5)).text_color(t.text).child("All MCP servers (and future ones)")),
        );
    }

    match mcp {
        Mcp::Loading if server_list.is_empty() => {
            list = list.child(div().px(px(6.)).py(px(6.)).text_size(px(11.5)).text_color(t.text_muted).child("Loading MCP servers…"));
        }
        Mcp::Failed(err) => {
            list = list.child(div().px(px(6.)).py(px(6.)).text_size(px(11.5)).text_color(t.text_muted).child(err.clone()));
        }
        _ => {}
    }

    for (s_ix, server) in server_list.iter().enumerate() {
        let server_matches = query.is_empty() || server.server.to_lowercase().contains(&query);
        let matching_tools: Vec<&McpToolInfo> = server
            .tools
            .iter()
            .filter(|tool| {
                query.is_empty()
                    || server_matches
                    || tool.name.to_lowercase().contains(&query)
                    || tool.description.to_lowercase().contains(&query)
            })
            .collect();
        if !server_matches && matching_tools.is_empty() {
            continue;
        }
        let state = server_state(&agent.tools.mcp, &server.server, &server.tools);
        let summary = server_summary(&agent.tools.mcp, &server.server, &server.tools);
        let expanded = !query.is_empty() || sheet.expanded.contains(&server.server);
        let has_tools = !server.tools.is_empty();

        let srv_toggle = server.server.clone();
        let srv_tools = server.tools.clone();
        let all_names = all_server_names.clone();
        let doc_srv = doc.clone();
        let node_srv = node_id.clone();

        let srv_expand = server.server.clone();
        let hover = t.hover_bg;
        list = list.child(
            h_flex()
                .id(("flow-tools-srv", s_ix))
                .w_full()
                .h(px(28.))
                .px(px(6.))
                .gap(px(6.))
                .rounded(px(6.))
                .bg(t.surface_subtle)
                .hover(move |style| style.bg(hover))
                .child(
                    div()
                        .id(("flow-tools-srv-chk", s_ix))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let srv = srv_toggle.clone();
                            let tools = srv_tools.clone();
                            let names = all_names.clone();
                            edit_tools(&doc_srv, &node_srv, move |grants| toggle_server(grants, &srv, &tools, &names), cx);
                        })
                        .child(checkbox(state, &t)),
                )
                .child(
                    h_flex()
                        .id(("flow-tools-srv-exp", s_ix))
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_tools_server_expanded(&srv_expand, cx);
                        }))
                        .when(has_tools, |row| {
                            row.child(
                                Icon::new(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                                    .size(px(12.))
                                    .text_color(t.text_muted),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(geometry::title_case(&server.server)),
                        )
                        .child(div().flex_1())
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(summary)),
                ),
        );

        if expanded {
            for (t_ix, tool) in matching_tools.iter().enumerate() {
                let on = tool_on(&agent.tools.mcp, &server.server, &tool.name);
                let srv = server.server.clone();
                let tool_name = tool.name.clone();
                let all_tools = server.tools.clone();
                let all_names = all_server_names.clone();
                let doc_tool = doc.clone();
                let node_tool = node_id.clone();
                let hover = t.hover_bg;
                list = list.child(
                    h_flex()
                        .id(("flow-tools-item", s_ix * 1024 + t_ix))
                        .w_full()
                        .min_h(px(26.))
                        .pl(px(26.))
                        .pr(px(6.))
                        .py(px(3.))
                        .gap(px(8.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(move |_, _, cx| {
                            let srv = srv.clone();
                            let name = tool_name.clone();
                            let tools = all_tools.clone();
                            let names = all_names.clone();
                            edit_tools(&doc_tool, &node_tool, move |grants| toggle_tool(grants, &srv, &name, &tools, &names), cx);
                        })
                        .child(checkbox(if on { Tri::On } else { Tri::Off }, &t))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(t.mono_font.clone())
                                        .text_size(px(11.5))
                                        .text_color(t.text)
                                        .child(tool.name.clone()),
                                )
                                .when(!tool.description.trim().is_empty(), |col| {
                                    col.child(
                                        div()
                                            .truncate()
                                            .text_size(px(10.5))
                                            .text_color(t.text_muted)
                                            .child(tool.description.trim().to_owned()),
                                    )
                                }),
                        ),
                );
            }
            if has_tools && matching_tools.is_empty() {
                list = list.child(div().pl(px(26.)).py(px(4.)).text_size(px(11.)).text_color(t.text_muted).child("No matching tools"));
            }
        }
    }

    // Add MCP server link.
    list = list.child(div().pt(px(8.)).child(ui::add_link("flow-tools-add-mcp", "Add MCP server…", &t).on_click(cx.listener(
        |this, _: &ClickEvent, _, cx| {
            this.mcp = Mcp::Idle;
            cx.emit(InspectorEvent::OpenMcpSettings);
        },
    ))));

    let card = ui::floating("flow-tools-sheet", SHEET_W, &t)
        .flex()
        .flex_col()
        .max_h(px(520.))
        .overflow_hidden()
        .child(
            h_flex()
                .flex_none()
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .gap(px(8.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(format!("{node_name} · Tools")),
                )
                .child(
                    div()
                        .id("flow-tools-close")
                        .cursor_pointer()
                        .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_muted))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.close_sheets(cx);
                        })),
                ),
        )
        .child(
            div().flex_none().px(px(10.)).pt(px(8.)).pb(px(4.)).child(
                ui::field_box(&t)
                    .h(px(28.))
                    .child(Icon::new(IconName::Search).size(px(13.)).text_color(t.text_faint))
                    .child(div().flex_1().child(Input::new(&sheet.search).appearance(false).px_0().py_0().text_size(px(12.)))),
            ),
        )
        .child(div().id("flow-tools-scroll").max_h(px(430.)).overflow_y_scroll().child(list))
        .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
            this.close_sheets(cx);
        }));

    deferred(div().absolute().top(px(12.)).right(px(ui::RIGHT_W + 12.)).child(card)).with_priority(2).into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn info(name: &str) -> McpToolInfo {
        McpToolInfo { name: name.to_owned(), description: String::new(), schema: None }
    }

    #[test]
    fn per_tool_toggles_promote_to_all_and_clean_up_empty() {
        let tools = vec![info("decompile"), info("list_funcs")];
        let servers = vec!["ida".to_owned(), "ghidra".to_owned()];
        let mut grants = ToolGrants::default();

        toggle_tool(&mut grants, "ida", "decompile", &tools, &servers);
        assert_eq!(server_state(&grants.mcp, "ida", &tools), Tri::Partial);
        assert_eq!(server_summary(&grants.mcp, "ida", &tools), "1 of 2");
        assert!(tool_on(&grants.mcp, "ida", "decompile"));
        assert!(!tool_on(&grants.mcp, "ida", "list_funcs"));

        toggle_tool(&mut grants, "ida", "list_funcs", &tools, &servers);
        assert_eq!(server_state(&grants.mcp, "ida", &tools), Tri::On);
        assert_eq!(grants.mcp, McpGrants::Some(BTreeMap::from([("ida".to_owned(), McpGrant::All)])));

        // Unticking one tool from McpGrants::All spells out the other servers and narrows ida to Only.
        grants.mcp = McpGrants::All;
        toggle_tool(&mut grants, "ida", "decompile", &tools, &servers);
        assert_eq!(server_state(&grants.mcp, "ida", &tools), Tri::Partial);
        assert_eq!(server_state(&grants.mcp, "ghidra", &[]), Tri::On);

        // Removing the last tool removes the server grant completely.
        toggle_tool(&mut grants, "ida", "list_funcs", &tools, &servers);
        assert_eq!(server_state(&grants.mcp, "ida", &tools), Tri::Off);
    }
}
