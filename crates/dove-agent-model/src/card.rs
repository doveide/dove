//! What the debug, service, build, lsp, web, edit and MCP tools found or did,
//! structured for the chat's tool cards. A card rides on its
//! [`crate::ToolCall`] to the UI only: the model reads the tool's text, which
//! says the same in words. It is saved with the session, so a reopened chat
//! draws the same cards.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum ToolCard {
    Debug(DebugCard),
    Service(ServiceCard),
    Build(BuildCard),
    Lsp(LspCard),
    Web(WebCard),
    Edit(EditCard),
    Mcp(McpCard),
}

impl ToolCard {
    /// What the card is the latest word on: a newer card of the same
    /// lineage supersedes it (a debug session's next stop, the same
    /// service's restart, the next build). Each edit is its own word, so an
    /// edit card's lineage is its content: only the very same change again
    /// stands for it.
    pub fn lineage(&self) -> String {
        match self {
            ToolCard::Debug(_) => "debug".to_owned(),
            ToolCard::Service(card) => format!("service:{}", card.name),
            ToolCard::Build(_) => "build".to_owned(),
            ToolCard::Lsp(LspCard::Rename { .. }) => "lsp:rename".to_owned(),
            ToolCard::Lsp(LspCard::References { .. }) => "lsp:references".to_owned(),
            ToolCard::Lsp(LspCard::Diagnostics { .. }) => "lsp:diagnostics".to_owned(),
            ToolCard::Web(WebCard::Search { .. }) => "web:search".to_owned(),
            ToolCard::Web(WebCard::Fetch { .. }) => "web:fetch".to_owned(),
            // Each call and lookup is its own word, as an edit is.
            ToolCard::Mcp(card) => {
                let mut hasher = DefaultHasher::new();
                card.hash(&mut hasher);
                format!("mcp:{:016x}", hasher.finish())
            }
            ToolCard::Edit(card) => {
                // Hashed so the key stays short; the lineage is never saved.
                let mut hasher = DefaultHasher::new();
                card.hash(&mut hasher);
                format!("edit:{:016x}", hasher.finish())
            }
        }
    }

    /// Every file path the card names, to rewrite (a worker's copy of the
    /// tree to the lead's).
    pub fn paths_mut(&mut self, mut f: impl FnMut(&mut PathBuf)) {
        fn place(place: &mut Option<Place>, f: &mut dyn FnMut(&mut PathBuf)) {
            if let Some(place) = place {
                f(&mut place.path);
            }
        }
        match self {
            ToolCard::Debug(card) => {
                place(&mut card.location, &mut f);
                for frame in &mut card.stack {
                    place(&mut frame.location, &mut f);
                }
            }
            ToolCard::Service(card) => f(&mut card.cwd),
            ToolCard::Build(card) => {
                for failure in &mut card.failures {
                    place(&mut failure.location, &mut f);
                }
                for diagnostic in &mut card.diagnostics {
                    place(&mut diagnostic.location, &mut f);
                }
            }
            ToolCard::Lsp(LspCard::Rename { files, .. }) => files.iter_mut().for_each(|file| f(&mut file.path)),
            ToolCard::Lsp(LspCard::References { refs, .. }) => refs.iter_mut().for_each(|reference| f(&mut reference.path)),
            ToolCard::Lsp(LspCard::Diagnostics { path, rows, .. }) => {
                if let Some(path) = path {
                    f(path);
                }
                for row in rows {
                    place(&mut row.location, &mut f);
                }
            }
            ToolCard::Web(_) | ToolCard::Mcp(_) => {}
            // As the model wrote them; only a path inside the worker's copy
            // changes, so a relative one stays as it was.
            ToolCard::Edit(card) => {
                for file in &mut card.files {
                    let mut path = PathBuf::from(&file.path);
                    f(&mut path);
                    if path.as_os_str() != std::ffi::OsStr::new(&file.path) {
                        file.path = path.to_string_lossy().into_owned();
                    }
                }
            }
        }
    }
}

/// A place in a file; `line` 1-based (0 when unknown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub path: PathBuf,
    pub line: u32,
    #[serde(default)]
    pub col: u32,
}

// ---------------------------------------------------------------- debug

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugState {
    Starting,
    Running,
    Paused,
    Ended,
}

/// A debug session where the agent left it: why it stopped and where, the
/// source there, the stack and the locals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DebugCard {
    /// The program's file name (`kestrel.exe`), or what was debugged.
    pub program: String,
    pub state: DebugState,
    /// Why it stopped (`Access violation reading 0x0`, `Breakpoint`), or how
    /// it ended.
    pub reason: String,
    /// The stop is an exception (or a crash).
    #[serde(default)]
    pub exception: bool,
    /// The focused frame's place.
    pub location: Option<Place>,
    /// Seconds from the start to this stop.
    pub after: Option<f64>,
    /// The source around the line.
    #[serde(default)]
    pub source: Vec<SourceLine>,
    #[serde(default)]
    pub stack: Vec<Frame>,
    #[serde(default)]
    pub locals: Vec<Local>,
    #[serde(default)]
    pub breakpoint_hits: u32,
    #[serde(default)]
    pub steps: u32,
    #[serde(default)]
    pub evaluations: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLine {
    pub number: u32,
    pub text: String,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub name: String,
    /// `main.cpp:16`, `ntdll.dll (disassembly)`.
    pub place: String,
    pub location: Option<Place>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Local {
    pub name: String,
    pub value: String,
    /// A null pointer (or none/nil): drawn as a warning.
    #[serde(default)]
    pub null: bool,
}

// ---------------------------------------------------------------- service

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    /// Waiting for its port or log line.
    Starting,
    /// Its readiness check passed.
    Ready,
    /// Running, with no readiness check.
    Running,
    /// Still running after the wait, not ready.
    NotReady,
    /// Running, and waiting for a person: for what, in a word or two
    /// (`input`, `a click`). The last line of its log is what it asks.
    Waiting {
        on: String,
    },
    /// Running, with no output and no work for a long time.
    Stalled,
    /// Running and answering its port, with an error: the status of the
    /// first page it served (a 5xx).
    ServesError {
        status: u16,
    },
    Exited {
        code: Option<i32>,
    },
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceCard {
    pub name: String,
    pub command: String,
    pub cwd: PathBuf,
    pub pid: u32,
    pub state: ServiceState,
    pub port: Option<u16>,
    /// Seconds it took to be ready.
    pub ready_in: Option<f64>,
    /// The last lines of its output; then, of one showing a dialog, a
    /// line with what the dialog says.
    #[serde(default)]
    pub log: Vec<String>,
    /// Unix milliseconds.
    pub started_at: i64,
    /// Seconds it ran, once it ended.
    pub ran_for: Option<f64>,
}

// ---------------------------------------------------------------- build

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildJob {
    Build,
    Check,
    Test,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    Running,
    Passed,
    Failed,
    TimedOut,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildCard {
    pub job: BuildJob,
    pub command: String,
    pub state: BuildState,
    #[serde(default)]
    pub passed: u32,
    #[serde(default)]
    pub failed: u32,
    #[serde(default)]
    pub skipped: u32,
    #[serde(default)]
    pub failures: Vec<TestFailure>,
    /// Errors first, then warnings (capped; the counts are whole).
    #[serde(default)]
    pub diagnostics: Vec<CardDiagnostic>,
    #[serde(default)]
    pub errors: u32,
    #[serde(default)]
    pub warnings: u32,
    /// Seconds.
    pub duration: Option<f64>,
    /// dove's Build pane and Problems show the run.
    #[serde(default)]
    pub watched: bool,
    /// The test project's key, so its failing tests can run again.
    pub tests: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestFailure {
    pub name: String,
    pub id: String,
    pub message: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
    pub location: Option<Place>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardDiagnostic {
    pub severity: Severity,
    pub location: Option<Place>,
    pub message: String,
}

// ---------------------------------------------------------------- lsp

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LspCard {
    Rename {
        from: String,
        to: String,
        server: String,
        edits: u32,
        files: Vec<RenamedFile>,
    },
    References {
        symbol: String,
        server: String,
        /// Every reference; `refs` lists the first of them by line.
        total: u32,
        files: u32,
        refs: Vec<Reference>,
    },
    Diagnostics {
        server: String,
        /// The file asked about; `None` for the workspace.
        path: Option<PathBuf>,
        errors: u32,
        warnings: u32,
        rows: Vec<CardDiagnostic>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamedFile {
    pub path: PathBuf,
    pub edits: u32,
    pub added: u32,
    pub removed: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub path: PathBuf,
    pub line: u32,
    /// The line's text, trimmed.
    pub text: String,
}

// ---------------------------------------------------------------- web

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WebCard {
    Search {
        query: String,
        answer: String,
        sources: Vec<WebSource>,
        /// The model that searched (`claude-haiku-4-5`).
        model: String,
        /// USD.
        cost: f64,
    },
    Fetch {
        url: String,
        status: u16,
        /// `readable text`, `JSON`, `text`, `image`.
        kind: String,
        /// Characters of text (bytes of an image).
        size: u64,
        title: Option<String>,
        /// The page's first sentence or so.
        quote: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSource {
    pub title: String,
    pub url: String,
}

// ---------------------------------------------------------------- mcp

/// A tool of an MCP server: a call of it, or a lookup of the servers' tools.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum McpCard {
    /// A call: the server as configured (`github`), the tool as the server
    /// names it (`create_issue`) and the arguments it was sent.
    Call {
        server: String,
        mcp_name: String,
        arguments: Vec<McpArgument>,
        /// A remote server dove has a login for: the call uses it.
        #[serde(default)]
        signed_in: bool,
    },
    /// A lookup (`mcp_search`): what it looked for and what it found, best
    /// first.
    Search { query: String, hits: Vec<McpHit> },
}

/// One argument of a call: a string as it is, anything else as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct McpArgument {
    pub name: String,
    pub value: String,
}

/// A tool a lookup found: its server, its name there and in dove
/// (`mcp__github_create_issue`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct McpHit {
    pub server: String,
    pub mcp_name: String,
    pub name: String,
}

// ---------------------------------------------------------------- edit

/// What an edit call changed, file by file, as its arguments say.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EditCard {
    pub files: Vec<EditCardFile>,
    /// A format dove no longer runs (shown only).
    pub legacy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EditCardFile {
    pub path: String,
    /// e.g. "replace", "lines 12–14", "diff", "block parse_args: replace",
    /// "delete", "move → b.rs".
    pub action: String,
    pub hunks: Vec<EditHunk>,
}

/// One change: the lines it took out and the lines it put in.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EditHunk {
    pub removed: Vec<String>,
    pub added: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_card_round_trips_through_json() {
        let card = ToolCard::Build(BuildCard {
            job: BuildJob::Test,
            command: "cargo test".into(),
            state: BuildState::Failed,
            passed: 12,
            failed: 1,
            skipped: 0,
            failures: vec![TestFailure {
                name: "tests::adds_wrong".into(),
                id: "lib␟tests::adds_wrong".into(),
                message: "assertion `left == right` failed".into(),
                expected: Some("5".into()),
                actual: Some("4".into()),
                location: Some(Place { path: "src/lib.rs".into(), line: 22, col: 9 }),
            }],
            diagnostics: vec![CardDiagnostic {
                severity: Severity::Warning,
                location: Some(Place { path: "src/lib.rs".into(), line: 7, col: 18 }),
                message: "unused variable `scale`".into(),
            }],
            errors: 0,
            warnings: 1,
            duration: Some(4.2),
            watched: true,
            tests: Some("cargo:.".into()),
        });
        let json = serde_json::to_value(&card).unwrap();
        assert_eq!(json["tool"], "build");
        assert_eq!(serde_json::from_value::<ToolCard>(json).unwrap(), card);
        let web = ToolCard::Web(WebCard::Fetch {
            url: "http://127.0.0.1:8080/".into(),
            status: 200,
            kind: "readable text".into(),
            size: 24_000,
            title: None,
            quote: Some("Hello.".into()),
        });
        let json = serde_json::to_string(&web).unwrap();
        assert_eq!(serde_json::from_str::<ToolCard>(&json).unwrap(), web);
    }

    #[test]
    fn mcp_cards_round_trip() {
        let call = ToolCard::Mcp(McpCard::Call {
            server: "github".into(),
            mcp_name: "create_issue".into(),
            arguments: vec![McpArgument { name: "repo".into(), value: "doveide/dove".into() }],
            signed_in: true,
        });
        let json = serde_json::to_value(&call).unwrap();
        assert_eq!((json["tool"].as_str(), json["op"].as_str()), (Some("mcp"), Some("call")));
        assert_eq!(serde_json::from_value::<ToolCard>(json).unwrap(), call);
        let search = ToolCard::Mcp(McpCard::Search {
            query: "create issue".into(),
            hits: vec![McpHit { server: "github".into(), mcp_name: "create_issue".into(), name: "mcp__github_create_issue".into() }],
        });
        assert_eq!(serde_json::from_str::<ToolCard>(&serde_json::to_string(&search).unwrap()).unwrap(), search);
    }

    fn edit(path: &str, old: &str, new: &str) -> ToolCard {
        ToolCard::Edit(EditCard {
            files: vec![EditCardFile {
                path: path.into(),
                action: "replace".into(),
                hunks: vec![EditHunk { removed: vec![old.into()], added: vec![new.into()] }],
            }],
            legacy: false,
        })
    }

    #[test]
    fn edit_cards_round_trip_and_never_supersede_each_other() {
        let card = edit("src/a.rs", "let n = 0;", "let n = items.len();");
        let json = serde_json::to_value(&card).unwrap();
        assert_eq!(json["tool"], "edit");
        assert_eq!(serde_json::from_value::<ToolCard>(json).unwrap(), card);
        let other = edit("src/a.rs", "let n = items.len();", "let n = items.len() + 1;");
        assert_ne!(card.lineage(), other.lineage(), "two edits are two words");
        assert_eq!(card.lineage(), card.clone().lineage());
        assert_ne!(
            card.lineage(),
            ToolCard::Build(BuildCard {
                job: BuildJob::Build,
                command: String::new(),
                state: BuildState::Passed,
                passed: 0,
                failed: 0,
                skipped: 0,
                failures: Vec::new(),
                diagnostics: Vec::new(),
                errors: 0,
                warnings: 0,
                duration: None,
                watched: false,
                tests: None,
            })
            .lineage()
        );
    }

    #[test]
    fn an_edit_cards_paths_follow_the_worker_copy_to_the_lead() {
        let mut card = edit("C:/copy/src/a.rs", "a", "b");
        card.paths_mut(|path| {
            if let Ok(rest) = path.strip_prefix("C:/copy") {
                *path = PathBuf::from("C:/main").join(rest);
            }
        });
        let ToolCard::Edit(card) = &card else { unreachable!() };
        assert!(card.files[0].path.starts_with("C:/main"), "{}", card.files[0].path);
        let mut relative = edit("src/a.rs", "a", "b");
        relative.paths_mut(|_| {});
        let ToolCard::Edit(relative) = &relative else { unreachable!() };
        assert_eq!(relative.files[0].path, "src/a.rs");
    }
}
