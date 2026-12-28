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

pub mod ai_session;
pub mod answer;
pub mod default;
pub mod diff;
pub mod gallery;
pub mod layout;
pub mod live_scene;
pub mod merge;
pub mod model;
pub mod ops;
pub mod ports;
pub mod project;
pub mod runs;
pub mod saves;
pub mod store;
pub mod templates;
pub mod validate;
pub mod verify;
pub mod versions;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub use default::{Definition, default_flow, off_flow};
pub use model::*;
pub use store::{FlowStore, Index, MappedBy, project_key};
pub use validate::{Problem, Severity, Target, validate};

/// A flow file's `format`.
pub const FORMAT: &str = "dove-flow";
/// The newest format version this build writes; older ones are migrated,
/// newer refused. Version 2 adds the nodes Open a pull request, On merge,
/// On issue and On pull request; a flow without them is still written as 1,
/// which dove 0.1.2 reads ([`version_of`]).
pub const VERSION: u32 = 2;
/// The built-in "Flock (default)"'s id.
pub const BUILTIN_ID: &str = "flock";
/// The "No flow" mode's id: one solo agent with no flow graph.
pub const OFF_ID: &str = "off";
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
    Newer {
        version: u64,
    },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Io(error) => write!(f, "Can't read the flow: {error}"),
            LoadError::Json(error) => write!(f, "The flow file is damaged: {error}"),
            LoadError::NotAFlow => f.write_str("This isn't a Flock flow file (.dove-flow)."),
            LoadError::Newer { version } => {
                write!(f, "This flow was made by a newer dove (format {version}). Update dove to open it.")
            }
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

/// `flow` as a file's text (this build's format, the version it needs).
pub fn to_json(flow: &Flow) -> String {
    let file = FlowFile { format: FORMAT.to_owned(), version: version_of(flow), flow: flow.clone() };
    serde_json::to_string_pretty(&file).expect("a flow serializes")
}

/// The format version a file of `flow` needs: 2 when a node of it (a team's
/// too) is of a kind version 1 doesn't have, so an older dove says the flow
/// is newer rather than damaged; else 1.
pub fn version_of(flow: &Flow) -> u32 {
    let mut nodes = flow.graph.nodes.iter().chain(flow.swarms.values().flat_map(|swarm| swarm.graph.nodes.iter()));
    let newer = nodes.any(|node| {
        matches!(
            node.kind,
            NodeKind::OpenPullRequest { .. } | NodeKind::OnMerge { .. } | NodeKind::OnIssue { .. } | NodeKind::OnPullRequest { .. }
        )
    });
    if newer { 2 } else { 1 }
}

/// Older formats up to [`VERSION`], one step at a time (`v1_to_v2`, …).
/// Version 2 only adds node kinds: a version 1 file reads as it is.
fn migrate(value: Json, version: u64) -> Result<Json, LoadError> {
    match version {
        1 | 2 => Ok(value),
        _ => Err(LoadError::NotAFlow),
    }
}

#[cfg(test)]
mod tests;
