//! Live Share, the agent side: teammates' doves connected peer to peer
//! (`dove-share`, driven by dove's Live Share layer) share their work and
//! their agents, so agents on different machines coordinate instead of
//! colliding.
//!
//! - [`wire`]: what one dove sends another (work state, agents, mail).
//! - [`state`]: the team as this dove sees it, per repository, and what a
//!   planned change would conflict with ([`state::registry`]).
//! - [`predict`]: the test merge: which lines of two versions of a file
//!   would conflict, each against its own base.
//! - [`bridge`]: teammates' agents on this process's Flock bus, as
//!   `@<handle>/<name>`, with mail carried over the session.
//!
//! The team guard (`guards`, detector `team_overlap`) stops an edit that
//! would conflict with a teammate's change until the agent has coordinated
//! with the teammate's agent.

pub mod bridge;
pub mod predict;
pub mod state;
pub mod wire;
