//! dove's language-server client.
//!
//! [`Client`] speaks JSON-RPC 2.0 over a server's stdio: the
//! initialize/initialized handshake, document sync (didOpen, incremental
//! didChange, didSave, didClose), hover, definition, type definition,
//! implementation, references, completion, signature help, rename,
//! formatting, document and workspace symbols, code
//! actions and their resolve, server-sent `workspace/applyEdit`, the work a
//! server reports under way (`$/progress`, rust-analyzer's serverStatus),
//! and shutdown. Reading and writing run on their own threads; requests
//! return futures that any executor (GPUI's included) can await, and
//! dropping one before it resolves cancels the request.
//!
//! [`LanguageServer`] supervises one server process: it spawns it without a
//! console window, runs the handshake, and restarts it with backoff when it
//! crashes, reporting what happens as [`Event`]s on one channel for the
//! server's whole life.
//!
//! [`registry`] is the data on every server dove knows (`servers.toml`):
//! the languages each covers, how to start it and how to install it.
//! [`locate`] finds a language's server on the machine (the user's path,
//! dove's own install, PATH), [`install`] puts one into dove's folder,
//! downloads checked against their pinned SHA-256.
//!
//! No UI and no editor types here: positions are converted with
//! [`PositionEncoding`], paths with [`path_to_uri`] / [`uri_to_path`].
//! [`compile_db`] makes clangd a compilation database for a C/C++ project
//! that has none.

mod client;
pub mod compile_db;
pub mod install;
pub mod locate;
mod position;
pub mod registry;
mod server;
mod transport;
mod uri;
#[cfg(fuzzing)]
pub use transport::fuzz;

#[cfg(test)]
mod fake;

use std::{fmt, sync::Arc, time::Duration};

pub use client::{ApplyEditRequest, Client, ServerInfo};
pub use lsp_types;
pub use position::PositionEncoding;
pub use server::{
    Backoff, Connection, LanguageServer, Launcher, ServerConfig, ServerState, StderrLog, spawn_process, spawn_process_logged,
};
pub use uri::{path_to_uri, uri_to_path};

/// What a server (or its supervisor) reports, in order.
#[derive(Debug)]
pub enum Event {
    /// The server finished the handshake. Sent again after every restart:
    /// documents open in the editor must be opened again.
    Started(Arc<ServerInfo>),
    /// `textDocument/publishDiagnostics`: the full set for one document.
    Diagnostics(lsp_types::PublishDiagnosticsParams),
    /// `$/progress` or `experimental/serverStatus` updated the server's
    /// indexing / loading status.
    Progress,
    /// `workspace/applyEdit`: apply the edit, then answer through the request.
    ApplyEdit(ApplyEditRequest),
    /// The server exited unexpectedly (or failed to start) and starts again
    /// after `restart_in`. Its diagnostics are stale until it does.
    Crashed { reason: String, attempt: u32, restart_in: Duration },
    /// The server crashed too often in a row and is not restarted.
    Failed(String),
    /// The server was shut down on request.
    Stopped,
}

/// Why a request or notification did not go through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The server is not running (starting, restarting or stopped).
    NotRunning,
    /// The connection closed before the server answered.
    Closed,
    /// The server answered with an error.
    Server { code: i64, message: String },
    /// The server sent something that is not what the protocol says.
    Protocol(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotRunning => f.write_str("the language server is not running"),
            Error::Closed => f.write_str("the language server closed the connection"),
            Error::Server { code, message } => write!(f, "language server error {code}: {message}"),
            Error::Protocol(message) => write!(f, "language server protocol error: {message}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T, E = Error> = std::result::Result<T, E>;
