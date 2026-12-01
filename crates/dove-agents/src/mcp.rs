//! MCP servers configured in other tools' configs (Claude Code, Codex,
//! Gemini CLI, opencode, Copilot CLI, Cursor), for Settings > MCP.
//!
//! Only each server's name and how it's reached (command + args, or URL)
//! are read. `env`, `headers` and auth blocks are never looked at, so no
//! secret leaves the config files. Missing or malformed files contribute
//! nothing; servers marked disabled are left out.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServer {
    pub name: Arc<str>,
    /// The tool whose config declares it (`"Claude Code"`, `"Codex"`, ...).
    pub source: &'static str,
    /// The file it was read from.
    pub config: PathBuf,
    pub scope: McpScope,
    pub transport: McpTransport,
}

/// Whether a server is set up for every project or only for this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpScope {
    /// A user-wide config (`~/.codex/config.toml`, `~/.claude.json`'s own
    /// `mcpServers`, ...).
    Global,
    /// A config inside the project (`.mcp.json`) or the
    /// project's entry in `~/.claude.json`.
    Project,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpTransport {
    Stdio { command: String, args: Vec<String> },
    /// Streamable HTTP or SSE.
    Http { url: String },
}

/// Every MCP server configured for `project` and for the user, grouped by
/// the tool whose config declares it: Claude Code, Codex, Gemini CLI, opencode, Copilot CLI, Cursor.
/// Blocking (reads a handful of small files).
pub fn scan(project: &Path) -> Vec<McpServer> {
    let Some(home) = dove_home::home_dir() else {
        return Vec::new();
    };
    let var_dir = |name: &str| env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let roots = Roots {
        codex_home: var_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
        home,
    };
    scan_in(&roots, project)
}

struct Roots {
    home: PathBuf,
    /// `~/.codex` (`CODEX_HOME`).
    codex_home: PathBuf,
}

fn scan_in(roots: &Roots, project: &Path) -> Vec<McpServer> {
    let home = &roots.home;
    let mut out = Vec::new();

    // Claude Code: user + this project's entry in ~/.claude.json, then .mcp.json.
    let claude_json = home.join(".claude.json");
    if let Some(doc) = read_json(&claude_json) {
        servers_map(doc.get("mcpServers"), "Claude Code", &claude_json, McpScope::Global, &mut out);
        if let Some(projects) = doc.get("projects").and_then(Value::as_object) {
            let key = normalize(&project.to_string_lossy());
            for (path, config) in projects {
                if normalize(path) == key {
                    servers_map(config.get("mcpServers"), "Claude Code", &claude_json, McpScope::Project, &mut out);
                }
            }
        }
    }
    json_servers(&project.join(".mcp.json"), "mcpServers", "Claude Code", McpScope::Project, &mut out);

    codex_toml(&roots.codex_home.join("config.toml"), &mut out);
    let global = |path: &Path, key: &str, source: &'static str, out: &mut Vec<McpServer>| {
        json_servers(path, key, source, McpScope::Global, out)
    };
    global(&home.join(".gemini").join("settings.json"), "mcpServers", "Gemini CLI", &mut out);
    let opencode = home.join(".config").join("opencode");
    global(&opencode.join("opencode.json"), "mcp", "opencode", &mut out);
    global(&opencode.join("opencode.jsonc"), "mcp", "opencode", &mut out);
    global(&home.join(".copilot").join("mcp-config.json"), "mcpServers", "Copilot CLI", &mut out);
    global(&home.join(".cursor").join("mcp.json"), "mcpServers", "Cursor", &mut out);
    out
}

/// A JSON file whose `key` holds a name → server map.
fn json_servers(path: &Path, key: &str, source: &'static str, scope: McpScope, out: &mut Vec<McpServer>) {
    if let Some(doc) = read_json(path) {
        servers_map(doc.get(key), source, path, scope, out);
    }
}

fn servers_map(map: Option<&Value>, source: &'static str, config: &Path, scope: McpScope, out: &mut Vec<McpServer>) {
    let Some(map) = map.and_then(Value::as_object) else { return };
    for (name, server) in map {
        if let Some(transport) = server.as_object().and_then(json_transport) {
            out.push(McpServer {
                name: name.as_str().into(),
                source,
                config: config.to_path_buf(),
                scope,
                transport,
            });
        }
    }
}

/// One server entry in any of the JSON dialects:
/// - `command: "npx", args: [...]` (Claude, Cursor, Gemini, Copilot);
/// - `command: ["npx", ...]` (opencode `type: "local"`);
/// - `url` (most), `httpUrl` (Gemini streamable HTTP), `serverUrl` (Windsurf-style).
///
/// `enabled: false` or `disabled: true` drops it.
fn json_transport(server: &Map<String, Value>) -> Option<McpTransport> {
    if server.get("enabled").and_then(Value::as_bool) == Some(false)
        || server.get("disabled").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let strings = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    };
    match server.get("command") {
        Some(Value::String(command)) if !command.is_empty() => {
            return Some(McpTransport::Stdio { command: command.clone(), args: strings(server.get("args")) });
        }
        Some(Value::Array(_)) => {
            let mut parts = strings(server.get("command"));
            if !parts.is_empty() {
                let command = parts.remove(0);
                parts.extend(strings(server.get("args")));
                return Some(McpTransport::Stdio { command, args: parts });
            }
        }
        _ => {}
    }
    ["url", "httpUrl", "serverUrl"]
        .iter()
        .find_map(|key| server.get(*key).and_then(Value::as_str).filter(|u| !u.is_empty()))
        .map(|url| McpTransport::Http { url: url.to_owned() })
}

/// Codex's `config.toml`: `[mcp_servers.<name>]` with `command`/`args` or `url`.
fn codex_toml(path: &Path, out: &mut Vec<McpServer>) {
    let Some(text) = read(path) else { return };
    let doc: toml::Table = match text.parse() {
        Ok(doc) => doc,
        Err(err) => {
            log::debug!("ignoring malformed {}: {err}", path.display());
            return;
        }
    };
    let Some(servers) = doc.get("mcp_servers").and_then(toml::Value::as_table) else { return };
    for (name, server) in servers {
        let Some(server) = server.as_table() else { continue };
        if server.get("enabled").and_then(toml::Value::as_bool) == Some(false) {
            continue;
        }
        let transport = if let Some(command) = server.get("command").and_then(toml::Value::as_str) {
            let args = server
                .get("args")
                .and_then(toml::Value::as_array)
                .map(|items| items.iter().filter_map(toml::Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            McpTransport::Stdio { command: command.to_owned(), args }
        } else if let Some(url) = server.get("url").and_then(toml::Value::as_str) {
            McpTransport::Http { url: url.to_owned() }
        } else {
            continue;
        };
        out.push(McpServer {
            name: name.as_str().into(),
            source: "Codex",
            config: path.to_path_buf(),
            scope: McpScope::Global,
            transport,
        });
    }
}

fn read(path: &Path) -> Option<String> {
    match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                log::debug!("can't read {}: {err}", path.display());
            }
            None
        }
    }
}

/// Parse JSON, falling back to JSONC (comments, trailing commas) as
/// opencode, Gemini and VS Code-style configs allow.
fn read_json(path: &Path) -> Option<Value> {
    let text = read(path)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    serde_json::from_str(text)
        .or_else(|_| serde_json::from_str(&strip_jsonc(text)))
        .map_err(|err| log::debug!("ignoring malformed {}: {err}", path.display()))
        .ok()
}

/// Remove `//` and `/* */` comments, then trailing commas, outside strings.
fn strip_jsonc(text: &str) -> String {
    strip_trailing_commas(&strip_comments(text))
}

fn strip_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            in_string = b != b'"';
            i += 1;
            continue;
        }
        match (b, bytes.get(i + 1)) {
            (b'/', Some(b'/')) => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            (b'/', Some(b'*')) => {
                i += 2;
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            _ => {
                in_string = b == b'"';
                out.push(b);
                i += 1;
            }
        }
    }
    // Only ASCII delimiters decide what's dropped, and comments go whole, so
    // the bytes are still UTF-8.
    String::from_utf8(out).unwrap_or_default()
}

/// Drop commas directly (modulo whitespace) before `}` or `]`, outside strings.
fn strip_trailing_commas(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            in_string = b != b'"';
        } else if b == b'"' {
            in_string = true;
            out.push(b);
        } else if b == b',' {
            let next = bytes[i + 1..].iter().position(|c| !c.is_ascii_whitespace());
            if !next.is_some_and(|n| matches!(bytes[i + 1 + n], b'}' | b']')) {
                out.push(b);
            }
        } else {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Paths as Claude Code keys them in `projects`: forward slashes, no
/// trailing slash, no `\\?\` prefix, case-insensitive on Windows.
fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let path = path.trim_end_matches('/');
    if cfg!(windows) { path.to_lowercase() } else { path.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn stdio(command: &str, args: &[&str]) -> McpTransport {
        McpTransport::Stdio { command: command.to_owned(), args: args.iter().map(|a| (*a).to_owned()).collect() }
    }

    fn http(url: &str) -> McpTransport {
        McpTransport::Http { url: url.to_owned() }
    }

    fn found(servers: &[McpServer], source: &str) -> Vec<(String, McpTransport)> {
        let mut found = servers
            .iter()
            .filter(|s| s.source == source)
            .map(|s| (s.name.to_string(), s.transport.clone()))
            .collect::<Vec<_>>();
        // Map order depends on serde_json's `preserve_order` feature.
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        roots: Roots,
        project: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("code").join("app");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&project).unwrap();
        let roots = Roots { codex_home: home.join(".codex"), home };
        Fixture { _dir: dir, roots, project }
    }

    #[test]
    fn nothing_configured() {
        let f = fixture();
        assert!(scan_in(&f.roots, &f.project).is_empty());
    }

    #[test]
    fn claude_user_project_and_mcp_json() {
        let f = fixture();
        let project_key = f.project.to_string_lossy().replace('\\', "/");
        write(
            &f.roots.home.join(".claude.json"),
            &format!(
                r#"{{
                  "mcpServers": {{
                    "fs": {{ "type": "stdio", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem"], "env": {{ "TOKEN": "secret" }} }},
                    "linear": {{ "type": "http", "url": "https://mcp.linear.app/mcp", "headers": {{ "Authorization": "Bearer secret" }} }}
                  }},
                  "projects": {{
                    "{project_key}/": {{ "mcpServers": {{ "db": {{ "command": "uvx", "args": ["mcp-db"] }} }} }},
                    "/somewhere/else": {{ "mcpServers": {{ "other": {{ "command": "x" }} }} }}
                  }}
                }}"#
            ),
        );
        write(
            &f.project.join(".mcp.json"),
            r#"{ "mcpServers": { "sentry": { "type": "sse", "url": "https://mcp.sentry.dev/sse" } } }"#,
        );
        let servers = scan_in(&f.roots, &f.project);
        assert_eq!(
            found(&servers, "Claude Code"),
            [
                ("db".to_owned(), stdio("uvx", &["mcp-db"])),
                ("fs".to_owned(), stdio("npx", &["-y", "@modelcontextprotocol/server-filesystem"])),
                ("linear".to_owned(), http("https://mcp.linear.app/mcp")),
                ("sentry".to_owned(), http("https://mcp.sentry.dev/sse")),
            ]
        );
        let sentry = servers.iter().find(|s| &*s.name == "sentry").unwrap();
        assert_eq!(sentry.config, f.project.join(".mcp.json"));
        let scope = |name: &str| servers.iter().find(|s| &*s.name == name).unwrap().scope;
        assert_eq!(scope("sentry"), McpScope::Project);
        assert_eq!(scope("db"), McpScope::Project);
        assert_eq!(scope("fs"), McpScope::Global);
        assert!(!format!("{servers:?}").contains("secret"));
    }

    #[test]
    fn codex_toml_servers() {
        let f = fixture();
        write(
            &f.roots.codex_home.join("config.toml"),
            r#"
model = "gpt-5"

[mcp_servers.docs]
command = "npx"
args = ["-y", "docs-mcp"]
env = { API_KEY = "secret" }

[mcp_servers.remote]
url = "https://example.com/mcp"
bearer_token_env_var = "TOKEN"

[mcp_servers.off]
command = "nope"
enabled = false
"#,
        );
        let servers = scan_in(&f.roots, &f.project);
        assert_eq!(
            found(&servers, "Codex"),
            [
                ("docs".to_owned(), stdio("npx", &["-y", "docs-mcp"])),
                ("remote".to_owned(), http("https://example.com/mcp")),
            ]
        );
    }

    #[test]
    fn gemini_copilot_cursor() {
        let f = fixture();
        write(
            &f.roots.home.join(".gemini/settings.json"),
            r#"{
              // Gemini allows comments
              "theme": "Default",
              "mcpServers": {
                "stream": { "httpUrl": "https://example.com/mcp", "headers": { "X": "secret" } },
                "local": { "command": "python", "args": ["-m", "srv"], "cwd": "./srv", },
              },
            }"#,
        );
        write(
            &f.roots.home.join(".copilot/mcp-config.json"),
            r#"{ "mcpServers": { "gh": { "type": "local", "command": "gh-mcp", "args": [], "tools": ["*"] } } }"#,
        );
        write(
            &f.roots.home.join(".cursor/mcp.json"),
            r#"{ "mcpServers": { "web": { "url": "https://example.com/sse" }, "bad": { "args": ["x"] } } }"#,
        );
        let servers = scan_in(&f.roots, &f.project);
        assert_eq!(
            found(&servers, "Gemini CLI"),
            [
                ("local".to_owned(), stdio("python", &["-m", "srv"])),
                ("stream".to_owned(), http("https://example.com/mcp")),
            ]
        );
        assert_eq!(found(&servers, "Copilot CLI"), [("gh".to_owned(), stdio("gh-mcp", &[]))]);
        assert_eq!(found(&servers, "Cursor"), [("web".to_owned(), http("https://example.com/sse"))]);
    }

    #[test]
    fn opencode_mcp_map() {
        let f = fixture();
        write(
            &f.roots.home.join(".config/opencode/opencode.json"),
            r#"{
              "$schema": "https://opencode.ai/config.json",
              "mcp": {
                "local": { "type": "local", "command": ["bun", "x", "my-mcp"], "environment": { "K": "secret" } },
                "remote": { "type": "remote", "url": "https://example.com/mcp", "enabled": true },
                "off": { "type": "local", "command": ["x"], "enabled": false }
              }
            }"#,
        );
        let servers = scan_in(&f.roots, &f.project);
        assert_eq!(
            found(&servers, "opencode"),
            [
                ("local".to_owned(), stdio("bun", &["x", "my-mcp"])),
                ("remote".to_owned(), http("https://example.com/mcp")),
            ]
        );
    }

    #[test]
    fn malformed_files_are_ignored() {
        let f = fixture();
        write(&f.roots.home.join(".claude.json"), "{ not json");
        write(&f.roots.codex_home.join("config.toml"), "[mcp_servers.x\ncommand =");
        write(&f.roots.home.join(".cursor/mcp.json"), r#"{ "mcpServers": [1, 2] }"#);
        write(&f.project.join(".mcp.json"), r#"{ "mcpServers": { "ok": { "command": "srv" } } }"#);
        let servers = scan_in(&f.roots, &f.project);
        assert_eq!(servers.len(), 1);
        assert_eq!(&*servers[0].name, "ok");
    }

    #[test]
    fn jsonc_stripping_respects_strings() {
        let text = r#"{ "a": "http://x//y", /* c */ "b": [1, 2, ], // t
        "c": "q\"//", }"#;
        let value: Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(value["a"], "http://x//y");
        assert_eq!(value["b"], serde_json::json!([1, 2]));
        assert_eq!(value["c"], "q\"//");
        let with_comment = "{ \"a\": 1, // last\n }";
        let value: Value = serde_json::from_str(&strip_jsonc(with_comment)).unwrap();
        assert_eq!(value["a"], 1);
    }

    #[test]
    fn project_keys_normalize() {
        assert_eq!(normalize("C:\\Users\\me\\app\\"), normalize("C:/Users/me/app"));
        assert_eq!(normalize("\\\\?\\C:\\a"), normalize("C:/a"));
    }
}
