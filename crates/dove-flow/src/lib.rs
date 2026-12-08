//! Flock flows: the node graph a user designs for Flock (Agent, Team lead and
//! Swarm nodes, flow control, tools, triggers, Report to you; wires that run
//! next, hand work to, carry results or let agents talk), saved per user and
//! chosen per project or per chat.
//!
//! This crate is the model and its rules, shared by the runtime
//! (`dove_agent::flow`) and the editor (`dove::flow_editor`): the types and
//! their JSON format ([`model`], [`FlowFile`]), every node's ports and the wire
//! they make ([`ports`]), structural validation ([`validate`]), the built-in
//! default flow ([`default`]), the templates ([`templates`]) and the files
//! ([`store`]). No GPUI, no LLM.

pub mod answer;
pub mod default;
pub mod diff;
pub mod gallery;
pub mod merge;
pub mod model;
pub mod ports;
pub mod project;
pub mod runs;
pub mod saves;
pub mod store;
pub mod templates;
pub mod validate;
pub mod versions;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub use default::{Definition, default_flow};
pub use model::*;
pub use store::{FlowStore, Index, MappedBy, project_key};
pub use validate::{Problem, Severity, Target, validate};

/// A flow file's `format`.
pub const FORMAT: &str = "dove-flow";
/// The format version this build writes; older ones are migrated, newer refused.
pub const VERSION: u32 = 1;
/// The built-in "Flock (default)"'s id.
pub const BUILTIN_ID: &str = "flock";
/// The file extension (`.dove-flow`).
pub const EXTENSION: &str = "dove-flow";

/// A flow as a file holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowFile {
    pub format: String,
    pub version: u32,
    #[serde(flatten)]
    pub flow: Flow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    Io(String),
    /// Not JSON, or not a flow of this format.
    Json(String),
    NotAFlow,
    /// Made by a newer dove.
    Newer { version: u64 },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Io(error) => write!(f, "Can't read the flow: {error}"),
            LoadError::Json(error) => write!(f, "The flow file is damaged: {error}"),
            LoadError::NotAFlow => f.write_str("This isn't a Flock flow file (.dove-flow)."),
            LoadError::Newer { version } => {
                write!(f, "This flow was made by a newer dove (format {version}). Update dove to open it.")
            },
        }
    }
}

impl std::error::Error for LoadError {}

/// A flow file's text → the flow, migrating older versions.
pub fn parse(text: &str) -> Result<Flow, LoadError> {
    let value: Json = serde_json::from_str(text).map_err(|error| LoadError::Json(error.to_string()))?;
    if value.get("format").and_then(Json::as_str) != Some(FORMAT) {
        return Err(LoadError::NotAFlow);
    }
    let version = value.get("version").and_then(Json::as_u64).ok_or(LoadError::NotAFlow)?;
    if version > u64::from(VERSION) {
        return Err(LoadError::Newer { version });
    }
    let value = migrate(value, version)?;
    let file: FlowFile = serde_json::from_value(value).map_err(|error| LoadError::Json(error.to_string()))?;
    Ok(file.flow)
}

/// `flow` as a file's text (this build's format and version).
pub fn to_json(flow: &Flow) -> String {
    let file = FlowFile { format: FORMAT.to_owned(), version: VERSION, flow: flow.clone() };
    serde_json::to_string_pretty(&file).expect("a flow serializes")
}

/// Older formats up to [`VERSION`], one step at a time (`v1_to_v2`, …).
fn migrate(value: Json, version: u64) -> Result<Json, LoadError> {
    match version {
        1 => Ok(value),
        _ => Err(LoadError::NotAFlow),
    }
}

#[cfg(test)]
mod tests;
