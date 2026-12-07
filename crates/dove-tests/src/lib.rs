//! Tests for dove: a pluggable runner layer ([`TestRunner`]) with runners
//! for cargo, go, CTest, pytest, vitest, jest, `node --test`, `dotnet test`
//! and custom commands; discovery into a project › package › module › test
//! [`tree`]; runs streamed as [`TestEvent`]s ([`spawn`]); and the parsers
//! for each tool's output (libtest, `go test -json`, CTest, pytest, jest and
//! vitest JSON, TAP, JUnit XML, TRX).
//!
//! No UI here: dove's test explorer pane renders it.

pub mod formats;
mod model;
mod process;
mod runner;
pub mod runners;
pub mod tree;

pub use model::{
    CustomConfig, CustomFormat, Discovery, Failure, Kind, Location, Outcome, Project, TestCase, TestEvent, TestResult,
    resolve,
};
pub use process::{Output, RunHandle, output, output_lines, spawn};
pub use runner::{
    Command, DebugTarget, OutputParser, Progress, RunPlan, Selection, TestRunner, all, candidate_dirs, detect, runner,
};
