//! Settings › Tools and MCP servers: "From your other tools", the tool
//! servers Claude Code, Codex and the other tools set up for every project
//! that Dove doesn't have yet, added with one click (the old first run's
//! "Add to Flock").
//!
//! The servers come from [`dove_agents::mcp::scan`]: each one's name and how
//! it is reached, never `env` or headers, so no secret is copied. Only
//! user-wide servers are offered, and only names Dove lacks: nothing is
//! changed or removed. New entries go into Dove's own `mcp.json`.

use std::path::Path;

use dove_agents::mcp::{McpScope, McpServer, McpTransport};
use dove_agents::native;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::{pages::settings::kit, settings::store::RowCx, theme::tokens};

/// What the other tools have, as last scanned, and an add in progress.
#[derive(Default)]
struct Share {
    /// Their user-wide servers; `None` until the first scan ends.
    servers: Option<Vec<McpServer>>,
    adding: bool,
    error: Option<String>,
    _scan: Option<Task<()>>,
    _add: Option<Task<()>>,
}

impl Global for Share {}

/// Read the other tools' servers again (with Dove's own, see
/// [`super::mcp::reload`]).
pub fn rescan(cx: &mut App) {
    let folder = super::sheet::project_root(cx).or_else(native::agent_dir);
    let Some(folder) = folder else { return };
    let scan = cx.background_executor().spawn(async move { dove_agents::mcp::scan(&folder) });
    let task = cx.spawn(async move |cx| {
        let servers = scan.await;
        cx.update(|cx| {
            let share = cx.default_global::<Share>();
            share.servers = Some(servers.into_iter().filter(|server| server.scope == McpScope::Global).collect());
            share._scan = None;
            cx.refresh_windows();
        });
    });
    cx.default_global::<Share>()._scan = Some(task);
}

/// The servers to offer: user-wide ones whose names `known` lacks, one per
/// name, first seen first.
fn missing<'a>(servers: &'a [McpServer], known: &[&str]) -> Vec<&'a McpServer> {
    let mut out: Vec<&McpServer> = Vec::new();
    for server in servers.iter().filter(|server| server.scope == McpScope::Global) {
        if !known.contains(&&*server.name) && !out.iter().any(|seen| seen.name == server.name) {
            out.push(server);
        }
    }
    out
}

fn offer(cx: &App) -> Vec<McpServer> {
    let Some(servers) = cx.try_global::<Share>().and_then(|share| share.servers.as_deref()) else { return Vec::new() };
    let Some(known) = super::mcp::names(cx) else { return Vec::new() };
    let known: Vec<&str> = known.iter().map(String::as_str).collect();
    missing(servers, &known).into_iter().cloned().collect()
}

/// Whether the row shows: another tool has a server Dove lacks.
pub fn offered(cx: &App) -> bool {
    !offer(cx).is_empty() || cx.try_global::<Share>().is_some_and(|share| share.adding || share.error.is_some())
}

/// "A", "A and B", "A, B and C".
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_string(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// The row's line: "Claude Code and Codex have 2 servers Dove doesn't:
/// figcraft, sentry."
pub fn line(servers: &[McpServer]) -> String {
    let mut sources: Vec<&str> = Vec::new();
    for server in servers {
        if !sources.contains(&server.source) {
            sources.push(server.source);
        }
    }
    let verb = if sources.len() == 1 { "has" } else { "have" };
    let count = if servers.len() == 1 { "a server".to_string() } else { format!("{} servers", servers.len()) };
    let names: Vec<&str> = servers.iter().map(|server| &*server.name).collect();
    format!("{} {verb} {count} Dove doesn't: {}.", and_list(&sources), names.join(", "))
}

/// The server entry in Dove's `mcp.json`.
fn entry(transport: &McpTransport) -> Value {
    match transport {
        McpTransport::Stdio { command, args } => json!({"command": command, "args": args}),
        McpTransport::Http { url } => json!({"type": "http", "url": url}),
    }
}

/// Add `servers` under `mcpServers` of `path`, leaving names already there
/// and every other key alone. How many were added.
fn add_to(path: &Path, servers: &[McpServer]) -> anyhow::Result<usize> {
    let mut doc = match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
            .map_err(|error| anyhow::anyhow!("{} isn't valid JSON ({error}); left it alone", path.display()))?,
        Ok(_) => Value::Object(Map::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
        Err(error) => anyhow::bail!("couldn't read {}: {error}", path.display()),
    };
    let Some(root) = doc.as_object_mut() else { anyhow::bail!("{} isn't a JSON object", path.display()) };
    let Some(list) = root.entry("mcpServers").or_insert_with(|| Value::Object(Map::new())).as_object_mut() else {
        anyhow::bail!("{}'s mcpServers isn't an object", path.display())
    };
    let mut added = 0;
    for server in servers {
        if !list.contains_key(&*server.name) {
            list.insert(server.name.to_string(), entry(&server.transport));
            added += 1;
        }
    }
    if added > 0 {
        crate::settings::write_json(path, &doc)?;
    }
    Ok(added)
}

fn add(cx: &mut App) {
    let servers = offer(cx);
    let Some(dir) = native::agent_dir() else { return };
    if servers.is_empty() || cx.try_global::<Share>().is_some_and(|share| share.adding) {
        return;
    }
    let write = cx.background_executor().spawn(async move { add_to(&dir.join("mcp.json"), &servers) });
    let task = cx.spawn(async move |cx| {
        let result = write.await;
        cx.update(|cx| {
            let share = cx.default_global::<Share>();
            share.adding = false;
            share.error = result.err().map(|error| format!("Couldn't add them: {error:#}"));
            super::mcp::reload(cx);
            super::refresh_agent_state(cx);
        });
    });
    let share = cx.default_global::<Share>();
    share.adding = true;
    share.error = None;
    share._add = Some(task);
    cx.refresh_windows();
}

/// The row, in the Connected card under Dove's own servers.
pub fn row(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let servers = offer(cx);
    let (adding, error) = cx.try_global::<Share>().map_or((false, None), |share| (share.adding, share.error.clone()));
    let text = match &error {
        Some(error) => div().text_size(px(12.)).line_height(px(15.)).text_color(t.red).child(error.clone()),
        None => div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(line(&servers)),
    };
    let label = match (adding, servers.len()) {
        (true, _) => "Adding…",
        (false, 1) => "Add it",
        (false, _) => "Add them",
    };
    let button = kit::primary_button("mcp-share-add", label, &t, |_, cx| add(cx)).managed_tooltip(|window, cx| {
        Tooltip::new("Adds each one's command or URL to Dove's own servers. Keys and secrets aren't copied.").build(window, cx)
    });
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .w_full()
        .px(px(14.))
        .py(px(11.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(Icon::new(IconName::Download).size(px(15.)).text_color(t.text))
                        .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child("From your other tools")),
                )
                .child(text),
        )
        .when(!servers.is_empty(), |this| this.child(button))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn server(name: &str, source: &'static str, scope: McpScope, transport: McpTransport) -> McpServer {
        McpServer { name: name.into(), source, config: PathBuf::from(format!("{source}.json")), scope, transport }
    }

    fn stdio(command: &str) -> McpTransport {
        McpTransport::Stdio { command: command.into(), args: vec!["-y".into(), "a pkg".into()] }
    }

    fn sample() -> Vec<McpServer> {
        vec![
            server("figcraft", "Claude Code", McpScope::Global, stdio("npx")),
            server("figcraft", "Codex", McpScope::Global, stdio("npx")),
            server("apollo", "Codex", McpScope::Global, McpTransport::Http { url: "https://mcp.apollo.io/mcp".into() }),
            server("repo-only", "Claude Code", McpScope::Project, stdio("node")),
            server("sentry", "Gemini CLI", McpScope::Global, McpTransport::Http { url: "https://mcp.sentry.dev".into() }),
        ]
    }

    #[test]
    fn offers_user_wide_servers_dove_lacks_once() {
        let servers = sample();
        let offered: Vec<&str> = missing(&servers, &["apollo"]).iter().map(|server| &*server.name).collect();
        assert_eq!(offered, ["figcraft", "sentry"]);
        assert!(missing(&servers, &["apollo", "figcraft", "sentry"]).is_empty());
    }

    #[test]
    fn the_line_names_the_tools_and_servers() {
        let servers = sample();
        let offered: Vec<McpServer> = missing(&servers, &["apollo"]).into_iter().cloned().collect();
        assert_eq!(line(&offered), "Claude Code and Gemini CLI have 2 servers Dove doesn't: figcraft, sentry.");
        assert_eq!(line(&offered[..1]), "Claude Code has a server Dove doesn't: figcraft.");
    }

    #[test]
    fn adds_entries_and_keeps_what_is_there() {
        let dir = std::env::temp_dir().join(format!("dove-mcp-share-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers":{"apollo":{"command":"mine"}},"disabledServers":["x"]}"#).unwrap();
        let servers = sample();
        let offered: Vec<McpServer> = missing(&servers, &[]).into_iter().cloned().collect();
        assert_eq!(add_to(&path, &offered).unwrap(), 2);
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["mcpServers"]["apollo"], json!({"command": "mine"}));
        assert_eq!(doc["mcpServers"]["figcraft"], json!({"command": "npx", "args": ["-y", "a pkg"]}));
        assert_eq!(doc["mcpServers"]["sentry"], json!({"type": "http", "url": "https://mcp.sentry.dev"}));
        assert_eq!(doc["disabledServers"], json!(["x"]));
        std::fs::write(&path, "not json").unwrap();
        assert!(add_to(&path, &offered).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
