//! The tools' wire format: typed requests (argument objects) and replies
//! (parsed tolerantly: unknown keys are ignored and optional keys default,
//! so a newer engine that adds fields keeps working; anything missing is
//! reported, never invented). No I/O: [`crate::Client::call`] sends the
//! arguments and returns the reply these parse.
//!
//! Ported from Zword's own desktop client (`gui/src/mcp` of Zword 0.2.2,
//! Apache-2.0; see `crates/dove-binary/THIRD_PARTY.md`).

pub mod annotations;
pub mod apk;
pub mod apply_type;
pub mod axml;
pub mod blocks;
pub mod bytes;
pub mod calls;
pub mod class;
pub mod classes;
pub mod common;
pub mod container;
pub mod data_at;
pub mod debug;
pub mod decompile;
pub mod define_types;
pub mod dex;
pub mod diff;
pub mod emulate;
pub mod entropy;
pub mod excerpt;
pub mod firmware;
pub mod flow;
pub mod functions;
pub mod graph;
pub mod headers;
pub mod instructions;
pub mod interop;
pub mod ir;
pub mod kernel;
pub mod libsig;
pub mod managed;
pub mod origin;
pub mod overview;
pub mod patch;
pub mod pe_resources;
pub mod prototypes;
pub mod references;
pub mod resolve;
pub mod search;
pub mod settle;
pub mod slots;
pub mod strings;
pub mod sweep;
pub mod sweeps;
pub mod symbols;
pub mod text;
pub mod types;
pub mod units;

pub use common::{BinaryRef, Preparing, ReplyError, Status, hex, parse_address};
