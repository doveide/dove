//! Builds for dove: which build system a folder uses ([`detect`]), the
//! commands that build, check and test it ([`Project::plan`]), running them
//! as child processes with their output streamed as [`BuildEvent`]s
//! ([`spawn`]), the compiler diagnostics parsed out of that output, and what
//! the project can run ([`Project::run_options`]).
//!
//! Diagnostics come from cargo's JSON messages, gcc and clang
//! (`file:line:col: error: …`), MSVC and tsc (`file(line,col): error C1234: …`),
//! CMake (`CMake Error at file:line`), go build, vet and test, and eslint.
//! No UI here: dove's build and problems panes render the events.

pub mod ansi;
mod detect;
pub mod paint;
mod parse;
mod paths;
mod run;
mod targets;

use std::{path::PathBuf, time::Duration};

pub use detect::{CARGO_PROGRESS, Job, Plan, Project, Step, System, cmake_build, detect};
pub use parse::{Parser, Tool, cargo_progress_bar};
pub use paths::RootTrimmer;
pub use run::{BuildHandle, read_lines, spawn};
pub use targets::{Config, RunCommand, RunOptions, Scope, Selection, Target};

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
    Note,
    Help,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
            Severity::Help => "help",
        }
    }
}

/// One problem a tool reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// The file, absolute when it could be resolved. `None` for problems
    /// that belong to no file (a failed link, a missing tool).
    pub path: Option<PathBuf>,
    /// 1-based; 0 when the tool gave no line.
    pub line: u32,
    /// 1-based; 0 when the tool gave no column.
    pub col: u32,
    /// Where the problem ends (1-based line, 1-based exclusive column), when
    /// the tool said.
    pub end: Option<(u32, u32)>,
    pub severity: Severity,
    /// The tool's code for it: `E0425`, `clippy::needless_return`,
    /// `-Wunused-variable`, `C2065`, `TS2304`.
    pub code: Option<String>,
    pub message: String,
    /// Which tool said so: `rustc`, `clippy`, `build` (a C/C++ compiler),
    /// `clang-tidy`, `msvc`, `cmake`, `go`, `vet`, `go test`, `tsc`, `eslint`.
    pub source: &'static str,
    /// Notes, help and secondary locations that go with it.
    pub related: Vec<Related>,
}

/// A note, help message or secondary location attached to a [`Diagnostic`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Related {
    pub path: Option<PathBuf>,
    /// 1-based; 0 when there is no location.
    pub line: u32,
    /// 1-based; 0 when there is no location.
    pub col: u32,
    pub severity: Severity,
    pub message: String,
}

/// What a running build reports, in order.
#[derive(Clone, Debug)]
pub enum BuildEvent {
    /// The run began; `command` is the main command as a user would type it.
    Started {
        command: String,
    },
    /// One line of output, possibly with ANSI colour sequences.
    Line(String),
    Diagnostic(Diagnostic),
    /// How far the build is: ninja's `[done/total]`, make's `[ 42%]` (out
    /// of 100) or cargo's finished crates (no total).
    Progress {
        done: u32,
        total: Option<u32>,
    },
    /// Every step ran (or one failed, or the run was stopped).
    Finished {
        success: bool,
        duration: Duration,
    },
}
