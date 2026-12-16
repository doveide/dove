//! Binary analysis for dove: the Zword engine (`vendor/zword`, compiled in)
//! run inside dove's own process.
//!
//! An [`Engine`] owns a Tokio runtime and one Zword server per set of import
//! roots: a project folder and the inbox ([`stage`]), where files opened
//! from outside a project are copied. Every server shares the engine's
//! store, so an analysis done for the Binary view serves the agents too.
//! Clients reach a server over in-memory streams ([`Engine::connect`]):
//! dove's agents with Zword's compact tool set, the Binary view through a
//! [`Client`] with every tool.
//!
//! Parsing and analysis run in worker processes, each dove started again
//! with [`worker::SWITCH`] ([`worker::run_if_asked`] in `main`): a file that
//! crashes or exhausts the analysis takes its worker with it, never dove.

mod client;
mod engine;
pub mod libsets;
pub mod paths;
pub mod sniff;
pub mod stage;
pub mod wire;
pub mod worker;

pub use client::{CallError, Client};
pub use engine::{Config, DebugTarget, Engine, Tools};
