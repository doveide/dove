//! Floating Report to you destinations sheet: floats beside the inspector when
//! opened from a Report to you node. Lets users configure external MCP
//! destinations (Slack, Linear, GitHub, or any configured MCP tool) with enable
//! toggles, per-destination `When` overrides, target/channel arguments (with
//! schema enum support), and `Summary` vs `Full report` content.

use dove_agents::native::McpToolInfo;
use dove_flow::model::{Destination, NodeId, NodeKind, ReportContent, ReportNode, ReportWhen};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, input::Input, v_flex};
use gpui_kit::*;
use serde_json::{Map, Value as Json};

use super::{
    doc::FlowDoc,
    geometry,
    inspector::{Inspector, InspectorEvent, Mcp, json_text, put_arg},
    ui,
};
use crate::theme::tokens;

const SHEET_W: f32 = 360.;

const SUGGESTED: [(&str, &str, Option<ReportWhen>); 3] = [
    ("slack", "post the result to a channel", None),
    ("linear", "create an issue when the flow fails", Some(ReportWhen::OnFailure)),
    ("github", "comment on the PR the flow worked on", None),
];

const POSTING: [&str; 6] = ["post_message", "send_message", "create_issue", "add_issue_comment", "create_comment", "comment"];
const CONTENT_ARGS: [&str; 9] = ["text", "body", "content", "message", "markdown", "description", "title", "blocks", "summary"];

const WHENS: [(Option<ReportWhen>, &str); 4] = [
    (None, "Same as report"),
    (Some(ReportWhen::Always), "Always"),
    (Some(ReportWhen::OnFailure), "Only on failure"),
    (Some(ReportWhen::OnSuccess), "Only on success"),
];

pub fn when_label(when: Option<ReportWhen>) -> &'static str {
    WHENS.iter().find(|(choice, _)| *choice == when).map_or("Same as report", |(_, label)| *label)
}

pub fn posting_tool(tools: &[McpToolInfo]) -> Option<String> {
    POSTING.iter().find(|name| tools.iter().any(|tool| tool.name == **name)).map(|name| (*name).to_owned()).or_else(|| {
        tools
            .iter()
            .find(|tool| ["post", "send", "create", "comment"].iter().any(|verb| tool.name.contains(verb)))
            .or_else(|| tools.first())
            .map(|tool| tool.name.clone())
    })
}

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

pub fn arg_choices(tool: Option<&McpToolInfo>, key: &str) -> Vec<String> {
    tool.and_then(|tool| tool.schema.as_ref())
        .and_then(|schema| schema.get("properties"))
        .and_then(|props| props.get(key))
        .and_then(|prop| prop.get("enum"))
        .and_then(Json::as_array)
        .map(|choices| choices.iter().map(json_text).collect())
        .unwrap_or_default()
}

fn edit_report(doc: &WeakEntity<FlowDoc>, node: &NodeId, f: impl FnOnce(&mut ReportNode) + 'static, cx: &mut App) {
    let _ = doc.update(cx, |doc, cx| {
        doc.update_node(
            node,
            None,
            |kind| {
                if let NodeKind::ReportToYou(report) = kind {
                    f(report);
                }
            },
            cx,
        )
    });
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    inspector: &mut Inspector,
    node_id: &NodeId,
    report: &ReportNode,
    window: &mut Window,
    cx: &mut Context<Inspector>,
) -> AnyElement {
    let t = tokens(cx);
    let doc = inspector.doc_weak();
    let owner = format!("report:{node_id}");

    let mut content = v_flex().w_full().gap(px(10.)).p(px(12.));

    // Chat card (always on).
    content = content.child(
        h_flex()
            .w_full()
            .p(px(10.))
            .gap(px(10.))
            .rounded(px(8.))
            .bg(t.surface_subtle)
            .child(Icon::new(IconName::MessageSquare).size(px(15.)).text_color(t.text_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .gap(px(2.))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Task chat"))
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child("Always receives the report")),
            )
            .child(div().text_size(px(11.)).text_color(t.text_muted).child("always on")),
    );

    // Existing external destinations.
    for (ix, dest) in report.destinations.iter().enumerate() {
        let tool_info = inspector.mcp.tool(&dest.server, &dest.tool).cloned();
        let key = arg_key(dest, tool_info.as_ref());
        let choices = arg_choices(tool_info.as_ref(), &key);
        let value = dest.args.get(&key).map(json_text).unwrap_or_default();

        let toggle_doc = doc.clone();
        let toggle_node = node_id.clone();
        let enabled = dest.enabled;
        let toggle = crate::pages::settings::kit::toggle(("flow-dest-on", ix), enabled, &t, move |on, _, cx| {
            edit_report(
                &toggle_doc,
                &toggle_node,
                move |r| {
                    if let Some(d) = r.destinations.get_mut(ix) {
                        d.enabled = on;
                    }
                },
                cx,
            );
        });

        let rm_doc = doc.clone();
        let rm_node = node_id.clone();

        let when_val = dest.when;
        let when_doc = doc.clone();
        let when_node = node_id.clone();
        let when_select = ui::select(("flow-dest-when", ix), when_label(when_val), None, &t).on_click(move |event, window, cx| {
            let items = WHENS
                .iter()
                .map(|&(choice, label)| {
                    let doc = when_doc.clone();
                    let node = when_node.clone();
                    crate::kit::MenuItem::new(label).checked(choice == when_val).on_select(move |_, cx| {
                        edit_report(
                            &doc,
                            &node,
                            move |r| {
                                if let Some(d) = r.destinations.get_mut(ix) {
                                    d.when = choice;
                                }
                            },
                            cx,
                        );
                    })
                })
                .collect();
            super::open_menu(items, event.position(), 180., window, cx);
        });

        let is_full = dest.content == ReportContent::Full;
        let content_doc = doc.clone();
        let content_node = node_id.clone();
        let content_opts = ui::select(("flow-dest-content", ix), if is_full { "Full report" } else { "Summary" }, None, &t).on_click(
            move |event, window, cx| {
                let items = [(ReportContent::Summary, "Summary"), (ReportContent::Full, "Full report")]
                    .into_iter()
                    .map(|(mode, label)| {
                        let doc = content_doc.clone();
                        let node = content_node.clone();
                        crate::kit::MenuItem::new(label)
                            .checked(mode == if is_full { ReportContent::Full } else { ReportContent::Summary })
                            .on_select(move |_, cx| {
                                edit_report(
                                    &doc,
                                    &node,
                                    move |r| {
                                        if let Some(d) = r.destinations.get_mut(ix) {
                                            d.content = mode;
                                        }
                                    },
                                    cx,
                                );
                            })
                    })
                    .collect();
                super::open_menu(items, event.position(), 150., window, cx);
            },
        );

        let arg_control: AnyElement = if !choices.is_empty() {
            let arg_doc = doc.clone();
            let arg_node = node_id.clone();
            let key_clone = key.clone();
            let cur = value.clone();
            let shown = if cur.is_empty() { format!("Pick {key}") } else { cur.clone() };
            ui::select(("flow-dest-arg-sel", ix), shown, None, &t)
                .on_click(move |event, window, cx| {
                    let items = choices
                        .iter()
                        .map(|choice| {
                            let doc = arg_doc.clone();
                            let node = arg_node.clone();
                            let k = key_clone.clone();
                            let v = choice.clone();
                            crate::kit::MenuItem::new(choice.clone()).checked(choice == &cur).on_select(move |_, cx| {
                                let (k, v) = (k.clone(), v.clone());
                                edit_report(
                                    &doc,
                                    &node,
                                    move |r| {
                                        if let Some(d) = r.destinations.get_mut(ix) {
                                            put_arg(&mut d.args, &k, &v, Some("string"), true);
                                        }
                                    },
                                    cx,
                                );
                            })
                        })
                        .collect();
                    super::open_menu(items, event.position(), 200., window, cx);
                })
                .into_any_element()
        } else {
            let arg_doc = doc.clone();
            let arg_node = node_id.clone();
            let key_clone = key.clone();
            let write = std::rc::Rc::new(move |text: String, cx: &mut App| {
                let k = key_clone.clone();
                let _ = arg_doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &arg_node,
                        Some("dest-arg"),
                        |kind| {
                            if let NodeKind::ReportToYou(report) = kind
                                && let Some(d) = report.destinations.get_mut(ix)
                            {
                                put_arg(&mut d.args, &k, &text, Some("string"), true);
                            }
                        },
                        cx,
                    )
                });
            });
            let state = inspector.line_field(&owner, format!("dest:{ix}:{key}"), &value, "#channel or target", write, window, cx);
            ui::field_box(&t)
                .h(px(28.))
                .font_family(t.mono_font.clone())
                .child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(11.5)))
                .into_any_element()
        };

        content = content.child(
            v_flex()
                .w_full()
                .p(px(10.))
                .gap(px(8.))
                .rounded(px(8.))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(Icon::new(IconName::LayoutGrid).size(px(14.)).text_color(t.text_secondary))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(geometry::title_case(&dest.server)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(t.mono_font.clone())
                                        .text_size(px(10.5))
                                        .text_color(t.text_muted)
                                        .child(dest.tool.clone()),
                                ),
                        )
                        .child(toggle)
                        .child({
                            let owner_rm = owner.clone();
                            div()
                                .id(("flow-dest-rm", ix))
                                .cursor_pointer()
                                .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_muted))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.clear_owner_lines(&owner_rm);
                                    edit_report(
                                        &rm_doc,
                                        &rm_node,
                                        move |r| {
                                            if ix < r.destinations.len() {
                                                r.destinations.remove(ix);
                                            }
                                        },
                                        cx,
                                    );
                                }))
                        }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(64.))
                                .flex_none()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(key),
                        )
                        .child(div().flex_1().min_w_0().child(arg_control)),
                )
                .child(h_flex().w_full().gap(px(8.)).child(when_select).child(div().flex_1()).child(content_opts)),
        );
    }

    // Suggested destinations for configured servers not yet added.
    let servers = inspector.mcp.servers().to_vec();
    for (s_ix, &(srv_name, hint, default_when)) in SUGGESTED.iter().enumerate() {
        let Some(server) = servers.iter().find(|s| s.server.eq_ignore_ascii_case(srv_name)) else { continue };
        if report.destinations.iter().any(|d| d.server.eq_ignore_ascii_case(srv_name)) {
            continue;
        }
        let Some(tool) = posting_tool(&server.tools) else { continue };
        let add_doc = doc.clone();
        let add_node = node_id.clone();
        let srv_owned = server.server.clone();
        let hover = t.hover_bg;
        content = content.child(
            h_flex()
                .id(("flow-dest-suggest", s_ix))
                .w_full()
                .p(px(9.))
                .gap(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_dashed()
                .border_color(t.border_strong)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, _, cx| {
                    let dest = Destination {
                        server: srv_owned.clone(),
                        tool: tool.clone(),
                        args: Map::new(),
                        content: ReportContent::Summary,
                        enabled: true,
                        when: default_when,
                    };
                    edit_report(&add_doc, &add_node, move |r| r.destinations.push(dest), cx);
                })
                .child(Icon::new(IconName::Plus).size(px(13.)).text_color(t.text_muted))
                .child(
                    v_flex()
                        .flex_1()
                        .child(div().text_size(px(12.)).text_color(t.text).child(format!("Add {}", geometry::title_case(&server.server))))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(hint)),
                ),
        );
    }

    // Add any MCP tool as a destination.
    let add_any_doc = doc.clone();
    let add_any_node = node_id.clone();
    let this_weak = cx.entity().downgrade();
    let mcp_loading = matches!(inspector.mcp, Mcp::Loading);
    content = content.child(
        ui::add_link("flow-dest-add-any", if mcp_loading { "Loading MCP tools…" } else { "Add a destination" }, &t).on_click(
            move |event, window, cx| {
                let mut items: Vec<crate::kit::MenuItem> = Vec::new();
                for srv in &servers {
                    if srv.tools.is_empty() {
                        continue;
                    }
                    items.push(crate::kit::MenuItem::section(geometry::title_case(&srv.server)));
                    for tool in &srv.tools {
                        let doc = add_any_doc.clone();
                        let node = add_any_node.clone();
                        let s = srv.server.clone();
                        let tname = tool.name.clone();
                        items.push(crate::kit::MenuItem::new(tool.name.clone()).on_select(move |_, cx| {
                            let dest = Destination {
                                server: s.clone(),
                                tool: tname.clone(),
                                args: Map::new(),
                                content: ReportContent::Summary,
                                enabled: true,
                                when: None,
                            };
                            edit_report(&doc, &node, move |r| r.destinations.push(dest), cx);
                        }));
                    }
                }
                if items.is_empty() {
                    items.push(crate::kit::MenuItem::new("No MCP tools available").disabled(true));
                }
                items.push(crate::kit::MenuItem::separator());
                let this = this_weak.clone();
                items.push(crate::kit::MenuItem::new("Add MCP server…").icon(IconName::Plus).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.mcp = Mcp::Idle;
                        cx.emit(InspectorEvent::OpenMcpSettings);
                    });
                }));
                super::open_menu(items, event.position(), 260., window, cx);
            },
        ),
    );

    let card = ui::floating("flow-report-sheet", SHEET_W, &t)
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
                .child(div().flex_1().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Report destinations"))
                .child(
                    div()
                        .id("flow-report-close")
                        .cursor_pointer()
                        .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_muted))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.close_sheets(cx);
                        })),
                ),
        )
        .child(div().id("flow-report-scroll").max_h(px(470.)).overflow_y_scroll().child(content))
        .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
            if !super::menu_open(cx) {
                this.close_sheets(cx);
            }
        }));

    deferred(div().absolute().top(px(12.)).right(px(ui::RIGHT_W + 12.)).child(card)).with_priority(2).into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn info(name: &str, schema: Option<Json>) -> McpToolInfo {
        McpToolInfo { name: name.to_owned(), description: String::new(), schema }
    }

    #[test]
    fn posting_tool_prefers_known_posting_verbs() {
        let tools = vec![info("list_channels", None), info("post_message", None)];
        assert_eq!(posting_tool(&tools).as_deref(), Some("post_message"));
        let fallback = vec![info("list_items", None), info("create_note", None)];
        assert_eq!(posting_tool(&fallback).as_deref(), Some("create_note"));
    }

    #[test]
    fn arg_key_and_choices_read_schema() {
        let tool = info(
            "post_message",
            Some(serde_json::json!({
                "properties": {
                    "text": { "type": "string" },
                    "room": { "type": "string", "enum": ["#eng", "#ops"] }
                },
                "required": ["room", "text"]
            })),
        );
        let dest = Destination {
            server: "slack".into(),
            tool: "post_message".into(),
            args: Map::new(),
            content: ReportContent::Summary,
            enabled: true,
            when: None,
        };
        assert_eq!(arg_key(&dest, Some(&tool)), "room");
        assert_eq!(arg_choices(Some(&tool), "room"), vec!["#eng", "#ops"]);
    }
}
