//! Flock, dove's own agent, as the app runs it.
//!
//! - [`model`]: the session model Flock produces (the `dove-agent-model`
//!   crate, re-exported).
//! - [`native`]: Flock's runtime (`dove-agent`): sessions, credentials,
//!   the model catalog and MCP sign-in.
//! - [`mcp`]: MCP servers configured in other tools' config files.
//! - [`auto_resume`]: sessions dove resumed by itself, until a turn of
//!   theirs ends.

pub mod acp;
pub mod auto_resume;
pub mod mcp;
pub mod native;
pub mod sessions;

pub use dove_agent_model as model;
pub use dove_agent_model::*;
