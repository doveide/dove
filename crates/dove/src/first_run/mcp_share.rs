//! "Add to Flock": give Flock the user-wide MCP servers other tools have.
//!
//! The servers come from [`dove_agents::mcp::scan`] (name and how each is
//! reached, never `env` or headers, so no secret is copied). Only servers
//! set up for every project are added, and only names Flock lacks: nothing
//! is changed or removed. New entries go into Flock's own `mcp.json` in
//! dove's agent folder.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use dove_agents::mcp::{McpScope, McpServer, McpTransport};
use serde_json::{Map, Value, json};

/// What the MCP row says and what adding would add.
#[derive(Clone, Debug, Default)]
pub struct Survey {
    /// Distinct server names configured anywhere.
    pub count: usize,
    /// The config files they come from, first seen first.
    pub files: Vec<PathBuf>,
    /// The user-wide servers Flock lacks, one per name.
    pub missing: Vec<McpServer>,
}

/// Survey `servers` for Flock. `flock_names` are the servers in Flock's own
/// `mcp.json`, which the scan doesn't read.
pub fn plan(servers: &[McpServer], flock_names: &HashSet<String>) -> Survey {
    let mut names: Vec<&str> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    for server in servers {
        if !names.contains(&&*server.name) {
            names.push(&server.name);
        }
        if !files.contains(&server.config) {
            files.push(server.config.clone());
        }
    }
    let mut missing: Vec<McpServer> = Vec::new();
    for server in servers.iter().filter(|server| server.scope == McpScope::Global) {
        if !flock_names.contains(&*server.name) && !missing.iter().any(|known| known.name == server.name) {
            missing.push(server.clone());
        }
    }
    Survey { count: names.len(), files, missing }
}

/// The names in Flock's own `mcp.json`. Blocking.
pub fn flock_names() -> HashSet<String> {
    let Some(path) = dove_agents::native::agent_dir().map(|dir| dir.join("mcp.json")) else {
        return HashSet::new();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|doc| doc.get("mcpServers").and_then(Value::as_object).map(|map| map.keys().cloned().collect()))
        .unwrap_or_default()
}

/// Add `missing` to Flock's `mcp.json`. Blocking. The number of entries
/// added, or the failure.
pub fn share(missing: &[McpServer]) -> Result<usize, String> {
    let dir = dove_agents::native::agent_dir().ok_or_else(|| "Flock has no configuration folder".to_string())?;
    add_json(&dir.join("mcp.json"), missing)
}

fn add_json(path: &Path, servers: &[McpServer]) -> Result<usize, String> {
    let mut doc = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .map_err(|err| format!("{} isn't valid JSON ({err}); left it alone", path.display()))?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
        Err(err) => return Err(format!("couldn't read {}: {err}", path.display())),
    };
    let mut added = 0;
    for server in servers {
        if insert_server(&mut doc, &server.name, entry(&server.transport)) {
            added += 1;
        }
    }
    if added > 0 {
        crate::settings::write_json(path, &doc).map_err(|err| format!("{err:#}"))?;
    }
    Ok(added)
}

/// The server entry in Flock's `mcp.json`.
fn entry(transport: &McpTransport) -> Value {
    match transport {
        McpTransport::Stdio { command, args } => json!({"command": command, "args": args}),
        McpTransport::Http { url } => json!({"type": "http", "url": url}),
    }
}

/// Put `entry` under `mcpServers.<name>` unless the name is taken. False
/// when it was, or when `doc` isn't an object.
fn insert_server(doc: &mut Value, name: &str, entry: Value) -> bool {
    let Some(root) = doc.as_object_mut() else { return false };
    let servers = root.entry("mcpServers").or_insert_with(|| Value::Object(Map::new()));
    let Some(servers) = servers.as_object_mut() else { return false };
    if servers.contains_key(name) {
        return false;
    }
    servers.insert(name.to_string(), entry);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn server(name: &str, source: &'static str, scope: McpScope, transport: McpTransport) -> McpServer {
        McpServer { name: name.into(), source, config: PathBuf::from(format!("{source}.json")), scope, transport }
    }

    fn stdio(command: &str) -> McpTransport {
        McpTransport::Stdio { command: command.into(), args: vec!["-y".into(), "pkg".into()] }
    }

    #[test]
    fn plans_only_user_wide_servers_flock_lacks() {
        let servers = [
            server("figcraft", "Claude Code", McpScope::Global, stdio("npx")),
            server("figcraft", "Codex", McpScope::Global, stdio("npx")),
            server("apollo", "Codex", McpScope::Global, McpTransport::Http { url: "https://mcp.apollo.io/mcp".into() }),
            server("repo-only", "Claude Code", McpScope::Project, stdio("node")),
            server("sentry", "Gemini CLI", McpScope::Global, McpTransport::Http { url: "https://mcp.sentry.dev".into() }),
        ];
        let flock = HashSet::from(["apollo".to_string()]);
        let survey = plan(&servers, &flock);
        assert_eq!(survey.count, 4);
        assert_eq!(survey.files.len(), 3);
        // apollo is in Flock's own config, repo-only is one project's;
        // figcraft once.
        let missing: Vec<&str> = survey.missing.iter().map(|server| &*server.name).collect();
        assert_eq!(missing, ["figcraft", "sentry"]);
        assert_eq!(survey.missing[0].source, "Claude Code");
    }

    #[test]
    fn entries_in_flocks_dialect() {
        assert_eq!(entry(&stdio("npx")), json!({"command": "npx", "args": ["-y", "pkg"]}));
        let http = McpTransport::Http { url: "https://x.dev/mcp".into() };
        assert_eq!(entry(&http), json!({"type": "http", "url": "https://x.dev/mcp"}));
    }

    #[test]
    fn inserting_keeps_existing_servers_and_keys() {
        let mut doc = json!({"numStartups": 3, "mcpServers": {"a": {"command": "old"}}});
        assert!(!insert_server(&mut doc, "a", json!({"command": "new"})));
        assert!(insert_server(&mut doc, "b", json!({"command": "b"})));
        assert_eq!(doc, json!({"numStartups": 3, "mcpServers": {"a": {"command": "old"}, "b": {"command": "b"}}}));
        let mut empty = json!({});
        assert!(insert_server(&mut empty, "c", json!({})));
        assert!(!insert_server(&mut json!([1]), "c", json!({})));
    }

    #[test]
    fn adding_writes_only_new_names() {
        let dir = std::env::temp_dir().join(format!("dove-mcp-share-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers": {"figcraft": {"command": "old"}}}"#).unwrap();
        let servers = [
            server("figcraft", "Claude Code", McpScope::Global, stdio("npx")),
            server("sentry", "Codex", McpScope::Global, McpTransport::Http { url: "https://mcp.sentry.dev".into() }),
        ];
        assert_eq!(add_json(&path, &servers).unwrap(), 1);
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            doc,
            json!({"mcpServers": {
                "figcraft": {"command": "old"},
                "sentry": {"type": "http", "url": "https://mcp.sentry.dev"}
            }})
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
