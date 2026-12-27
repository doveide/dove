//! Flock flows on the engine (flow-design.md §1–3): a [`dove_flow::Flow`]
//! compiled onto the agents, `task` tool, bus and spawner Flock already has,
//! plus the interpreter that moves tokens along runs-next wires.
//!
//! This module is the contract between two slices, which own its files:
//! - agents on flows (`compile`, `budget`, `talk`, `check`): what each agent
//!   node runs with, who it may hand work to and talk to, copies, budgets;
//! - the interpreter (`run`, and the `control`, `tool_nodes` and `report`
//!   modules it adds): triggers, control and tool nodes, continuations after
//!   a delegated agent, Report to you, the `FlowEvent` stream.
//!
//! The bodies are `todo!()` until those slices land; nothing calls them yet.
#![allow(dead_code, unused_imports)]

pub(crate) mod budget;
pub(crate) mod check;
pub(crate) mod compile;
mod control;
pub(crate) mod localize;
pub(crate) mod record;
mod report;
pub(crate) mod run;
pub(crate) mod sim;
pub(crate) mod talk;
mod tool_nodes;
pub(crate) mod trace;

pub(crate) use budget::{Admission, Budget, Gates, SeatHandle, SeatYield};
pub(crate) use compile::{Compiled, CompiledAgent, McpAllow, RunMode};
pub(crate) use dove_agent_model::{NodePath, RunId};
pub(crate) use run::{CopyRun, DeferredActivations, EntryOutcome, EntryWait, FlowRun, MergeGate, Payload, RunCx, RunReport};
pub(crate) use talk::{Kin, TalkPolicy};
