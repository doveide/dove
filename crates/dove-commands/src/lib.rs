//! GPUI-free command registry and keymap dispatcher for dove.
//!
//! # Architectural rule
//!
//! `dove-commands` is intentionally **100% GPUI-free**: it depends only on
//! `dove-types`, `serde`, and `serde_json`. Renderer adapters that bridge
//! [`CommandInvocation`] onto GPUI actions live strictly in `crates/dove`
//! (`src/commands.rs`).

pub mod keymap;
pub mod registry;

pub use keymap::{BindingSource, DispatchResult, KeyBindingEntry, KeymapDispatcher, format_sequence, parse_sequence};
pub use registry::{CommandDescriptor, CommandError, CommandGroup, CommandHandler, CommandInvocation, CommandOutcome, CommandRegistry};
