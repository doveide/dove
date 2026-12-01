//! MCP client (§6): configs and the hub. The only module using Tokio.
//! Slice 6.

pub mod config;
mod connect;
pub(crate) mod deferred;
pub mod hub;
mod naming;
mod sse;
mod tool;

#[cfg(test)]
pub(crate) mod tests;

pub use config::{McpServerConfig, McpTransport, allow_project_server, command_line, load_mcp_configs};
pub use hub::{McpAuth, McpChange, McpHub, McpStatus, McpToolInfo};
pub use naming::mcp_tool_name;
