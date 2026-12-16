//! MCP client (§6): configs and the hub. The only module using Tokio.
//! Slice 6.

mod builtin;
mod changes;
pub mod config;
mod connect;
pub(crate) mod deferred;
pub mod hub;
mod naming;
mod sse;
mod tool;

#[cfg(test)]
pub(crate) mod tests;

pub use builtin::{BuiltinOpen, BuiltinServer, Builtins, builtin_config};
pub use config::{
    McpServerConfig, McpTransport, NewServer, allow_project_server, command_line, load_mcp_configs, load_mcp_configs_with,
    new_server_config, save_server, set_server_enabled, split_command_line,
};
pub use hub::{McpAuth, McpChange, McpHub, McpPromptArgument, McpPromptInfo, McpStatus, McpToolInfo};
pub use naming::{mcp_tool_name, server_title, tool_words};
