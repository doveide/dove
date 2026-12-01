//! The Debug Adapter Protocol for dove's debugger.
//!
//! - [`transport`]: DAP's `Content-Length` framing, over an adapter's stdio
//!   or a TCP socket.
//! - [`protocol`]: the messages and the request/response bodies dove uses.
//! - [`client`]: one connection to an adapter: requests matched to their
//!   responses by sequence number, events, and the adapter's reverse
//!   requests (`runInTerminal`, `startDebugging`).
//! - [`session`]: a debug session driven through DAP's handshake
//!   (initialize, launch or attach, breakpoints, configurationDone), with
//!   threads, stacks, scopes and variables read lazily.
//! - [`adapter`]: the adapter registry (lldb-dap, CodeLLDB, Delve, debugpy,
//!   js-debug, netcoredbg), picked per language and found on this machine.
//! - [`install`]: installing a missing adapter on demand, with progress and
//!   cancellation.
//! - [`launch`]: launch configurations derived from what the project builds
//!   (dove-build's targets) and from `.dove/launch.json`.
//! - [`process`]: the processes the attach picker lists, and their runtime.
//!
//! No UI here: dove's debug pane renders a [`session::Session`].

pub mod adapter;
pub mod client;
pub mod install;
pub mod launch;
pub mod process;
pub mod protocol;
pub mod session;
pub mod transport;

pub use adapter::{AdapterCommand, AdapterId, Connect, Language};
pub use client::{Client, ClientEvent};
pub use launch::{LaunchConfig, RequestKind};
pub use session::{Session, SessionEvent};
