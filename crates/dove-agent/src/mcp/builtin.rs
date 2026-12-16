//! Servers built into the app that embeds dove-agent: they speak MCP over
//! an in-memory stream instead of a child process or HTTP. The app hands
//! the session a [`BuiltinServer`] per server; its config
//! ([`builtin_config`], transport [`McpTransport::Builtin`]) goes with the
//! others, so the user's `disabledServers` and Settings › MCP apply to it
//! like to any server.

use std::{fmt, future::Future, path::Path, pin::Pin, sync::Arc, time::Duration};

use super::config::{McpServerConfig, McpTransport};

/// The client's end of a built-in server's stream, once it is open.
pub type BuiltinOpen = Pin<Box<dyn Future<Output = anyhow::Result<tokio::io::DuplexStream>> + Send + 'static>>;

/// How long connecting to a built-in server and each of its requests may
/// take: analysis tools can run long, and nothing leaves the machine.
const TIMEOUT: Duration = Duration::from_secs(300);

/// A server the embedding app runs itself.
pub trait BuiltinServer: Send + Sync {
    /// The server's name: its tools are `mcp__<name>_<tool>`.
    fn name(&self) -> &str;

    /// Open a connection for a session whose project is `project`. Called on
    /// the hub's runtime; the server should run its own work elsewhere.
    fn open(&self, project: &Path) -> BuiltinOpen;
}

impl fmt::Debug for dyn BuiltinServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltinServer").field("name", &self.name()).finish_non_exhaustive()
    }
}

/// A session's built-in servers, by name.
pub type Builtins = Vec<Arc<dyn BuiltinServer>>;

/// The names of the servers dove builds in. Their tools are judged by
/// name (`crate::permissions::binary`), so no other server may take a name
/// whose tools would look like theirs, whether the built-in one runs or not.
const RESERVED: &[&str] = &["zword"];

/// The built-in server whose name `name` would pass for: its sanitized
/// form ([`super::mcp_tool_name`]'s) is the built-in's, or starts with it
/// and `_` (`Zword`, `zword-read`).
pub fn reserves(name: &str) -> Option<&'static str> {
    let server = super::naming::server_part(name);
    RESERVED.iter().copied().find(|builtin| server == *builtin || server.strip_prefix(builtin).is_some_and(|rest| rest.starts_with('_')))
}

/// Whether `config` may run under its name: a name a built-in server
/// reserves ([`reserves`]) only for that built-in itself.
pub fn may_run(config: &McpServerConfig) -> bool {
    match reserves(&config.name) {
        None => true,
        Some(builtin) => matches!(&config.transport, McpTransport::Builtin { id } if id == builtin && config.name == builtin),
    }
}

/// The config of the built-in server `name`: on, trusted (its tools' word
/// that they only read counts), no approval (nothing runs that the user
/// didn't install with the app), and its instructions read.
pub fn builtin_config(name: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.to_owned(),
        transport: McpTransport::Builtin { id: name.to_owned() },
        timeout: TIMEOUT,
        enabled: true,
        instructions: true,
        needs_approval: false,
        trust_hints: true,
    }
}
