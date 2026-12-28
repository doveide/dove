//! The builtin tools and the contract they share.
//!
//! Tiers: read/search/files/plan/ask/yield/task are `read` (spawning is
//! orchestration: the agents' own calls ask for themselves), write/edit
//! `write`, bash `exec` (critical commands always prompt). write, edit,
//! plan and ask are exclusive, everything else shared.
//!
//! An agent's requests list only its core tools; the rest are on demand,
//! run by name through `tool` ([`gateway`]).

pub mod ask;
pub mod bash;
pub mod browser;
pub mod build;
pub mod computer;
pub mod debug;
pub(crate) mod diagnose;
pub mod edit;
pub mod files;
pub mod gateway;
pub mod graph;
pub mod image;
pub mod lsp;
pub mod memory;
pub(crate) mod message;
pub(crate) mod numbered;
pub mod plan;
pub mod read;
pub(crate) mod scan;
pub mod scratch;
pub mod search;
pub mod service;
pub mod show_image;
pub mod task;
pub(crate) mod view;
pub mod waiting;
pub mod web;
pub mod write;
pub mod yield_;

#[cfg(test)]
mod foundation_tests;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod util;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

pub use ask::{AskAnswer, AskOption, AskQuestion};
use dove_agent_model::{Diff, Exit, ToolCard};
use dove_llm::{AbortSignal, Content, Json, ToolSpec, Usage};
pub use edit::{EditStore, file_version};
pub use image::{ShownImage, image_output};
pub use plan::{PlanItem, PlanState};
pub use scratch::Scratch;
pub use yield_::Yielded;

use crate::subagent::SubagentSpawner;

/// Approval tier: what a call can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Read,
    Write,
    Exec,
}

/// A call's tier, and why it must prompt regardless of the mode (bash
/// critical patterns such as `rm -rf /`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolTier {
    pub tier: Tier,
    pub override_reason: Option<String>,
}

/// Shared calls run together; an exclusive call waits for everything
/// before it and blocks everything after it. A call that changes files
/// (`Files`, the paths as the call names them) is exclusive too, except that
/// calls changing other files run alongside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Concurrency {
    Shared,
    Exclusive,
    Files(Vec<String>),
}

impl Concurrency {
    /// `Files` for the paths a call changes; `Exclusive` when it names none.
    pub fn files(paths: Vec<String>) -> Self {
        if paths.is_empty() { Self::Exclusive } else { Self::Files(paths) }
    }

    /// Whether two `Files` calls may touch the same file. Paths are compared
    /// by file name, so two spellings of one path never run at once.
    pub fn overlaps(a: &[String], b: &[String]) -> bool {
        let name = |path: &String| Path::new(path.trim()).file_name().map(|name| name.to_string_lossy().to_lowercase());
        a.iter().any(|one| b.iter().any(|other| name(one) == name(other)))
    }
}

/// A call's end, which the same tool's next call in the batch can wait
/// for: shared calls start together, so a tool whose calls must not
/// overtake each other (the browser's: type, then click, then wait) takes
/// turns in the order the model made them.
#[derive(Default)]
pub struct Turn {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Turn {
    pub fn finish(&self) {
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    /// Block until the call ended; `false` when `abort` fired first.
    pub fn wait(&self, abort: &AbortSignal) -> bool {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done {
            if abort.is_aborted() {
                return false;
            }
            done = self.changed.wait_timeout(done, Duration::from_millis(50)).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }
}

pub trait Tool: Send + Sync {
    /// The tool's name (`read`, `edit`, ...); titles, approvals, guards and
    /// compaction key on it.
    fn spec(&self) -> ToolSpec;

    fn tier(&self, args: &Json) -> ToolTier;

    /// The tier of a call that runs in `cwd`, the session's working
    /// directory (bash asks before removing it or a parent of it). Callers
    /// that know the directory use this; the default is [`tier`](Self::tier).
    fn tier_in(&self, args: &Json, _cwd: &Path) -> ToolTier {
        self.tier(args)
    }

    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Shared
    }

    /// Blocking; the loop runs calls on worker threads.
    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput;

    /// The tool this call really runs, with its arguments, when this one is
    /// a gateway (`mcp_call`): approvals, session grants and the transcript
    /// title then go by the target. `None`: the call is this tool.
    fn delegate(&self, _args: &Json) -> Option<(String, Json)> {
        None
    }

    /// The card a call of it shows from the start, before it runs (an MCP
    /// tool's server and arguments); `None`: only what it finds, if any.
    fn card(&self, _args: &Json) -> Option<ToolCard> {
        None
    }

    /// This tool as it should be for an agent on the model `model_id` (the
    /// edit tool's description leads with the format that model handles
    /// best); `None`: the same for every model.
    fn for_model(&self, _model_id: Option<&str>) -> Option<Arc<dyn Tool>> {
        None
    }

    /// Whether this tool is a placeholder for a listed tool this agent wasn't
    /// granted (`gateway::Refused`): calling it always returns a refusal.
    fn is_refused(&self) -> bool {
        false
    }
}

/// What a running call can reach.
pub struct ToolCx<'a> {
    pub cwd: &'a Path,
    /// The model's id of the call.
    pub call_id: &'a str,
    /// The id of the call's transcript item (`ToolCall::id`, `dove-tool-3`):
    /// how the IDE finds the session (or worker) a call belongs to.
    pub item_id: &'a str,
    /// The agent making the call: a Flock worker's unique name, `None` for
    /// the session's own agent. Item ids are unique within one agent.
    pub agent: Option<&'a str>,
    pub abort: &'a AbortSignal,
    /// Output so far, appended (the bash tail).
    pub progress: &'a (dyn Fn(&str) + Sync),
    /// What the call found so far, for its card in the chat (a service
    /// starting, a build running); the result's `details.card` ends it.
    pub card: &'a (dyn Fn(ToolCard) + Sync),
    /// File versions the session has seen (tags, provenance, edit registers),
    /// shared with its subagents.
    pub snapshots: &'a EditStore,
    /// `ask`.
    pub ui: &'a dyn ToolUi,
    /// `task`; `None` where subagents can't spawn.
    pub spawner: Option<&'a dyn SubagentSpawner>,
    /// Where spilled output goes.
    pub artifacts_dir: &'a Path,
    /// dove's agent directory (sessions, config, screenshots).
    pub agent_dir: &'a Path,
    /// Extra environment for commands the call runs (an isolated agent's
    /// `CARGO_TARGET_DIR`).
    pub env: &'a [(String, String)],
    /// The session's scratch folder ([`scratch`]); `None` outside a session
    /// (commands keep the system's temp folder).
    pub scratch: Option<&'a Arc<Scratch>>,
    /// The same tool's previous call in this batch, for a tool that takes
    /// turns in call order ([`Turn`]).
    pub after: Option<&'a Turn>,
    /// The agent's check runs (`bash`'s tests and builds), to tell a run
    /// again on files nothing changed since.
    pub checks: &'a bash::CheckRuns,
    /// Optional commit-time re-check called immediately before an edit or
    /// write mutates disk (used by Live Share to shrink the TOCTOU window).
    pub commit_check: Option<&'a (dyn Fn(&[edit::Preview]) -> Result<(), String> + Sync)>,
    /// Project-relative file ownership globs declared on this agent node
    /// (`AgentLimits::owns`) or passed on `TaskSpec::owns`. Empty means unrestricted.
    pub owns: &'a [String],
    /// Additional narrowing ownership globs (e.g. `TaskSpec::owns` when the
    /// flow node also declares static `AgentLimits::owns`). When non-empty,
    /// mutated paths must satisfy BOTH `owns` and `owns_narrow` so neither
    /// layer can broaden the other.
    pub owns_narrow: &'a [String],
}

fn format_glob_list(globs: &[String]) -> String {
    globs.iter().map(|g| format!("\"{g}\"")).collect::<Vec<_>>().join(", ")
}

fn ownership_violation_message_scoped(rel: &str, owns: &[String], owns_narrow: &[String]) -> String {
    let scope = match (owns.is_empty(), owns_narrow.is_empty()) {
        (false, true) => format!("[{}]", format_glob_list(owns)),
        (true, false) => format!("[{}]", format_glob_list(owns_narrow)),
        (false, false) => format!("[{}] ∩ [{}]", format_glob_list(owns), format_glob_list(owns_narrow)),
        (true, true) => "[]".to_owned(),
    };
    format!(
        "Ownership boundary violation: '{rel}' is outside this agent's declared owns globs ({scope}). Stay within your owned paths or coordinate via the lead."
    )
}

impl ToolCx<'_> {
    /// A model-supplied path made absolute against the session's folder
    /// ([`util::resolve_path`]), with `/tmp` as the scratch folder on Windows.
    pub fn resolve(&self, raw: &str) -> PathBuf {
        util::resolve_path_in(self.cwd, raw, self.scratch.map(|scratch| &**scratch))
    }

    /// Whether this call has any ownership boundary globs enforced.
    pub fn has_owns(&self) -> bool {
        !self.owns.is_empty() || !self.owns_narrow.is_empty()
    }

    pub(crate) fn ownership_violation(&self, rel: &str) -> String {
        ownership_violation_message_scoped(rel, self.owns, self.owns_narrow)
    }

    fn owns_matches_path(&self, rel: &str) -> bool {
        let primary_ok = self.owns.is_empty() || self.owns.iter().any(|glob| dove_flow::verify::glob_matches_path(glob, rel));
        let narrow_ok = self.owns_narrow.is_empty() || self.owns_narrow.iter().any(|glob| dove_flow::verify::glob_matches_path(glob, rel));
        primary_ok && narrow_ok
    }

    /// Enforce declared `owns` globs before mutating `abs` on disk.
    /// Empty `owns` means unrestricted; session scratch paths (`$TMPDIR`) are allowed.
    pub fn check_owns(&self, abs: &Path) -> Result<(), String> {
        if !self.has_owns() {
            return Ok(());
        }
        let norm_cwd = util::canonical_key(self.cwd);
        let norm_abs = util::canonical_key(abs);
        if let Some(scratch) = self.scratch {
            let scratch_dir = util::canonical_key(scratch.dir());
            if scratch.holds(&norm_abs) || norm_abs.starts_with(&scratch_dir) {
                return Ok(());
            }
        }
        let rel = match norm_abs.strip_prefix(&norm_cwd) {
            Ok(rest) => util::slash(rest),
            Err(_) => {
                let shown = util::display_path(self.cwd, abs);
                return Err(self.ownership_violation(&shown));
            }
        };
        if rel.is_empty() || rel == "." {
            return Err(self.ownership_violation("."));
        }
        if self.owns_matches_path(&rel) { Ok(()) } else { Err(self.ownership_violation(&rel)) }
    }

    /// Enforce declared `owns` globs on a bash path operand resolved against `dir`
    /// (expanding `{a,b}` brace groups and conservatively checking wildcard operands
    /// such as `src/billing/*.rs`).
    pub(crate) fn check_owns_bash_target(&self, dir: &Path, raw: &str) -> Result<(), String> {
        if !self.has_owns() {
            return Ok(());
        }
        if raw.contains(['{', '}']) {
            let Some(expanded) = expand_bash_braces(raw, 64) else {
                return Err(self.ownership_violation(raw));
            };
            for candidate in expanded {
                self.check_owns_bash_target_single(dir, &candidate)?;
            }
            return Ok(());
        }
        self.check_owns_bash_target_single(dir, raw)
    }

    fn check_owns_bash_target_single(&self, dir: &Path, raw: &str) -> Result<(), String> {
        let abs = util::resolve_path_in(dir, raw, self.scratch.map(|scratch| &**scratch));
        let has_glob = raw.contains(['*', '?', '[']);
        if !has_glob {
            return self.check_owns(&abs);
        }
        let norm_cwd = util::canonical_key(self.cwd);
        let norm_abs = util::canonical_key(&abs);
        if let Some(scratch) = self.scratch {
            let scratch_dir = util::canonical_key(scratch.dir());
            if scratch.holds(&norm_abs) || norm_abs.starts_with(&scratch_dir) {
                return Ok(());
            }
        }
        let rel = match norm_abs.strip_prefix(&norm_cwd) {
            Ok(rest) => util::slash(rest),
            Err(_) => {
                let shown = util::display_path(self.cwd, &abs);
                return Err(self.ownership_violation(&shown));
            }
        };
        if rel.is_empty() || rel == "." {
            return Err(self.ownership_violation("."));
        }
        let deep = rel.replace("**", "__a/__b");
        let wide = rel.replace('*', "___multi___");
        let q_num = rel.replace('?', "0");
        let q_alpha = rel.replace('?', "a");
        let layer_allows = |layer: &[String]| {
            layer.is_empty()
                || layer.iter().any(|glob| {
                    dove_flow::verify::glob_matches_path(glob, &rel)
                        && (deep == rel || dove_flow::verify::glob_matches_path(glob, &deep))
                        && (wide == rel || dove_flow::verify::glob_matches_path(glob, &wide))
                        && (q_num == rel
                            || (dove_flow::verify::glob_matches_path(glob, &q_num) && dove_flow::verify::glob_matches_path(glob, &q_alpha)))
                })
        };
        let allowed = layer_allows(self.owns) && layer_allows(self.owns_narrow);
        if allowed { Ok(()) } else { Err(self.ownership_violation(&rel)) }
    }
}

/// Expand bash `{a,b}` brace groups up to `limit`, failing closed (`None`) on
/// unbalanced braces, bash sequence expressions (`{a..z}` / `{1..5}`), or
/// expansions exceeding `limit`.
pub(crate) fn expand_bash_braces(raw: &str, limit: usize) -> Option<Vec<String>> {
    if has_brace_sequence(raw) {
        return None;
    }
    dove_flow::verify::expand_braces(raw, limit)
}

/// Returns `true` if any `{...}` group outside `[...]` has no top-level `,` and
/// contains `..` (e.g. `{a..z}`, `{1..5}`, `{..}`).
fn has_brace_sequence(raw: &str) -> bool {
    let chars: Vec<char> = raw.chars().collect();
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        if in_class {
            if chars[i] == ']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match chars[i] {
            '[' => in_class = true,
            '{' => {
                let mut depth = 0usize;
                let mut has_comma = false;
                let mut inner_class = false;
                let start = i + 1;
                let mut close = None;
                for (j, &c) in chars.iter().enumerate().skip(start) {
                    if inner_class {
                        if c == ']' {
                            inner_class = false;
                        }
                        continue;
                    }
                    match c {
                        '[' => inner_class = true,
                        '{' => depth += 1,
                        '}' => {
                            if depth == 0 {
                                close = Some(j);
                                break;
                            }
                            depth -= 1;
                        }
                        ',' if depth == 0 => has_comma = true,
                        _ => {}
                    }
                }
                if let Some(end) = close
                    && !has_comma
                {
                    let inner: String = chars[start..end].iter().collect();
                    if inner.contains("..") {
                        return true;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutput {
    pub content: Vec<Content>,
    pub is_error: bool,
    pub details: ToolDetails,
}

/// What the UI shows beside the result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolDetails {
    pub diff: Option<Diff>,
    /// More files the call changed, after `diff`'s (an `lsp` rename): each
    /// shown as an edit of its own.
    pub more_diffs: Vec<Diff>,
    pub locations: Vec<PathBuf>,
    /// `plan`: the whole plan after the call.
    pub plan: Option<Vec<PlanItem>>,
    /// The spill file of truncated output.
    pub artifact: Option<PathBuf>,
    /// `yield`: what the subagent submitted (`None` for a rejected call).
    pub yielded: Option<Yielded>,
    /// Images shown in the chat (`Item::Image`), beside the result.
    pub images: Vec<ShownImage>,
    /// What a request the call made to a model cost (`web` search), added
    /// to the session's totals.
    pub usage: Option<Usage>,
    /// What the call found, structured for its card in the chat (debug,
    /// service, build, lsp, web); the model reads the text, never this.
    pub card: Option<ToolCard>,
    /// Why a call failed, as a stable kind (`stale_tag`, `no_match`, ...),
    /// for loop detection; `None` on success or for tools that don't say.
    pub error_kind: Option<&'static str>,
    /// `bash`: how the command ended.
    pub exit: Option<Exit>,
}

pub trait ToolUi: Sync {
    /// Block until the user answers; `None` when dismissed or there is no UI.
    fn ask(&self, questions: Vec<AskQuestion>) -> Option<Vec<AskAnswer>>;
}

/// A tool the embedding app supplies (dove's `screenshot`), run like any
/// builtin: approved by its tier, on a worker thread, its images shown.
pub trait HostTool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// The JSON schema of the arguments.
    fn parameters(&self) -> Json;
    fn tier(&self, _args: &Json) -> Tier {
        Tier::Read
    }
    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Shared
    }
    /// Blocking. Images go to the model as `Content::Image` blocks and to
    /// the chat as `details.images` (see [`image_output`]).
    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput;
}

impl std::fmt::Debug for dyn HostTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("HostTool").field(&self.name()).finish()
    }
}

/// A [`HostTool`] as a [`Tool`].
pub(crate) struct Hosted(pub Arc<dyn HostTool>);

impl Tool for Hosted {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.0.name().to_owned(),
            description: self.0.description().to_owned(),
            parameters: self.0.parameters(),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        ToolTier { tier: self.0.tier(args), override_reason: None }
    }

    fn concurrency(&self, args: &Json) -> Concurrency {
        self.0.concurrency(args)
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        self.0.run(args, cx)
    }
}

/// What the embedding app watches of the tools' work: services (dove's
/// terminal tabs), builds (its Build pane and Problems) and browsers (its
/// live view).
#[derive(Clone, Debug, Default)]
pub struct Watch {
    pub services: Option<Arc<dyn service::ServiceWatch>>,
    pub builds: Option<Arc<dyn build::BuildWatch>>,
    pub browser: Option<Arc<dyn browser::live::BrowserWatch>>,
}

/// read, write, edit, bash, search, files, plan, ask, task, show_image, lsp,
/// browser, web, service, build (and computer where
/// [`dove_os::desktop::supported`]) — fresh instances
/// per session (plan keeps the session's plan, browser its tabs). `yield`
/// is added for subagents only ([`yield_::YieldTool`]); swap `task` for one
/// built from the discovered agents ([`task::TaskTool::new`]), `web` for
/// one that can search ([`web::WebTool::new`]) and `service` for one over
/// the session's services.
pub fn builtin_tools() -> Vec<Arc<dyn Tool>> {
    let mut tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(read::ReadTool),
        Arc::new(write::WriteTool),
        Arc::new(edit::EditTool::default()),
        Arc::new(bash::BashTool),
        Arc::new(search::SearchTool::default()),
        Arc::new(files::FilesTool::default()),
        Arc::new(plan::PlanTool::new()),
        Arc::new(ask::AskTool),
        Arc::new(task::TaskTool::new(&[], false)),
        Arc::new(show_image::ShowImageTool),
        Arc::new(lsp::LspTool),
        Arc::new(browser::BrowserTool::new()),
        Arc::new(web::WebTool::new(None)),
        Arc::new(service::ServiceTool::new(service::Services::new(None))),
        Arc::new(build::BuildTool::new(None)),
        Arc::new(memory::MemoryRecallTool::default()),
        Arc::new(memory::MemoryReadTool::default()),
    ];
    if dove_os::desktop::supported() {
        tools.push(Arc::new(computer::ComputerTool::new()));
    }
    if graph::enabled() {
        tools.push(Arc::new(graph::GraphTool));
    }
    tools
}

/// The current name of a tool that a stored list may still call by an
/// older one (agent definitions' `tools`, guard scopes): `grep` became
/// `search` and `glob` became `files`.
pub fn current_name(name: &str) -> &str {
    match name {
        "grep" => "search",
        "glob" => "files",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn builtin_tools_have_their_names_tiers_and_concurrency() {
        let tools = builtin_tools();
        let names: Vec<String> = tools.iter().map(|tool| tool.spec().name).collect();
        let mut expected = vec![
            "read",
            "write",
            "edit",
            "bash",
            "search",
            "files",
            "plan",
            "ask",
            "task",
            "show_image",
            "lsp",
            "browser",
            "web",
            "service",
            "build",
            "memory_recall",
            "memory_read",
        ];
        if dove_os::desktop::supported() {
            expected.push("computer");
        }
        assert_eq!(names, expected);
        let by_name = |name: &str| tools.iter().find(|tool| tool.spec().name == name).unwrap();
        let none = json!({});
        for (name, tier, concurrency) in [
            ("read", Tier::Read, Concurrency::Shared),
            ("write", Tier::Write, Concurrency::Exclusive),
            ("edit", Tier::Write, Concurrency::Exclusive),
            ("bash", Tier::Exec, Concurrency::Shared),
            ("search", Tier::Read, Concurrency::Shared),
            ("files", Tier::Read, Concurrency::Shared),
            ("plan", Tier::Read, Concurrency::Exclusive),
            ("ask", Tier::Read, Concurrency::Exclusive),
            ("task", Tier::Read, Concurrency::Shared),
            ("show_image", Tier::Read, Concurrency::Shared),
            ("browser", Tier::Read, Concurrency::Shared),
            ("web", Tier::Read, Concurrency::Shared),
            // No fields: `list`.
            ("service", Tier::Read, Concurrency::Shared),
            ("build", Tier::Exec, Concurrency::Shared),
            ("lsp", Tier::Read, Concurrency::Shared),
        ] {
            assert_eq!(by_name(name).tier(&none).tier, tier, "{name}");
            assert_eq!(by_name(name).concurrency(&none), concurrency, "{name}");
        }
        let bash = by_name("bash");
        // `pty` is not a parameter (no pseudo-terminal is allocated); a stray
        // one changes nothing.
        assert!(bash.spec().parameters["properties"].get("pty").is_none());
        assert_eq!(bash.concurrency(&json!({"pty": true})), Concurrency::Shared);
        assert_eq!(
            bash.tier(&json!({"command": "rm -rf /"})).override_reason.as_deref(),
            Some("Asks first: removes / (the root of the filesystem) — data loss that can't be undone")
        );
        let service = by_name("service");
        assert_eq!(service.tier(&json!({"op": "logs"})).tier, Tier::Read);
        assert_eq!(service.tier(&json!({"op": "list"})).tier, Tier::Read);
        assert_eq!(service.tier(&json!({"op": "stop"})).tier, Tier::Write);
        assert_eq!(service.tier(&json!({"op": "start"})).tier, Tier::Exec);
        let lsp = by_name("lsp");
        assert_eq!(lsp.tier(&json!({"op": "rename"})).tier, Tier::Write);
        assert_eq!(lsp.tier(&json!({"op": "code_actions", "apply": "1"})).tier, Tier::Write);
        assert_eq!(lsp.tier(&json!({"op": "code_actions"})).tier, Tier::Read);
        assert_eq!(lsp.concurrency(&json!({"op": "rename"})), Concurrency::Exclusive);
        let yield_tool = yield_::YieldTool::new(None);
        assert_eq!(yield_tool.spec().name, "yield");
        assert_eq!(yield_tool.tier(&none).tier, Tier::Read);
        assert_eq!(yield_tool.concurrency(&none), Concurrency::Shared);
    }

    #[test]
    fn check_owns_bash_target_expands_braces_and_blocks_traversal_escape() {
        let mut h = testing::Harness::new();
        h.owns = vec!["src/auth/**".into()];
        let cx = h.cx();

        // All alternatives inside owned scope -> allowed.
        assert!(cx.check_owns_bash_target(&h.root, "src/auth/{a.rs,b.rs}").is_ok());
        assert!(cx.check_owns_bash_target(&h.root, "src/auth/{*.rs,sub/*.rs}").is_ok());

        // Brace expansion with `..` escaping into `src/billing` -> rejected!
        let err = cx
            .check_owns_bash_target(&h.root, "src/auth/{a.rs,../billing/b.rs}")
            .expect_err("brace traversal out of src/auth/** must be rejected");
        assert!(err.contains("Ownership boundary violation:"), "{err}");
        assert!(err.contains("src/billing/b.rs"), "{err}");

        // Brace expansion combined with wildcard escaping out of owned dir -> rejected!
        assert!(cx.check_owns_bash_target(&h.root, "src/auth/{a.rs,../billing/*.rs}").is_err());

        // Unbalanced braces or sequence expressions fail closed!
        assert!(cx.check_owns_bash_target(&h.root, "src/auth/{a.rs,b.rs").is_err());
        assert!(cx.check_owns_bash_target(&h.root, "src/auth/a.rs}").is_err());
        assert!(cx.check_owns_bash_target(&h.root, "src/auth/{a..z}.rs").is_err());
    }

    #[test]
    fn check_owns_conjunction_prevents_either_layer_from_broadening_the_other() {
        let mut h = testing::Harness::new();
        // Trailing-slash directory prefix allows files inside `src/auth/` only.
        h.owns = vec!["src/auth/".into()];
        let cx = h.cx();
        assert!(cx.check_owns(&h.root.join("src/auth/login.rs")).is_ok());
        assert!(cx.check_owns(&h.root.join("src/auth/sub/token.rs")).is_ok());
        assert!(cx.check_owns(&h.root.join("src/billing.rs")).is_err());
        assert!(cx.check_owns(&h.root.join("src/auth_extra/login.rs")).is_err());

        // When node.owns (`owns`) is narrower than spec.owns (`owns_narrow`),
        // spec.owns CANNOT broaden node.owns.
        h.owns = vec!["src/auth/**".into()];
        h.owns_narrow = vec!["src/**".into()];
        let cx = h.cx();
        assert!(cx.check_owns(&h.root.join("src/auth/login.rs")).is_ok());
        let err = cx.check_owns(&h.root.join("src/billing.rs")).expect_err("spec.owns must not broaden node.owns");
        assert!(err.contains("Ownership boundary violation:") && err.contains("src/billing.rs"), "{err}");
        assert!(cx.check_owns_bash_target(&h.root, "src/*.rs").is_err());

        // When spec.owns (`owns_narrow`) is narrower than node.owns (`owns`),
        // node.owns CANNOT broaden spec.owns.
        h.owns = vec!["src/**".into()];
        h.owns_narrow = vec!["src/auth/login.rs".into()];
        let cx = h.cx();
        assert!(cx.check_owns(&h.root.join("src/auth/login.rs")).is_ok());
        assert!(cx.check_owns(&h.root.join("src/auth/other.rs")).is_err());
        assert!(cx.check_owns_bash_target(&h.root, "src/auth/*.rs").is_err());

        // Disjoint node.owns and spec.owns allow nothing.
        h.owns = vec!["src/auth/**".into()];
        h.owns_narrow = vec!["src/billing/**".into()];
        let cx = h.cx();
        assert!(cx.check_owns(&h.root.join("src/auth/login.rs")).is_err());
        assert!(cx.check_owns(&h.root.join("src/billing/charge.rs")).is_err());
    }
}
