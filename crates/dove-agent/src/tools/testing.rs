//! A scratch workspace and [`ToolCx`] for tool tests.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use dove_agent_model::ToolCard;
use dove_llm::{AbortSignal, Content, Json};

use super::{AskAnswer, AskQuestion, EditStore, Tool, ToolCx, ToolOutput, ToolUi, bash::CheckRuns};
use crate::subagent::SubagentSpawner;

static NEXT: AtomicU64 = AtomicU64::new(0);

pub struct Harness {
    pub root: PathBuf,
    pub artifacts: PathBuf,
    pub store: EditStore,
    pub checks: CheckRuns,
    pub abort: AbortSignal,
    /// What `ask` answers; `None` dismisses.
    pub answers: Option<Vec<AskAnswer>>,
    pub asked: Mutex<Vec<AskQuestion>>,
    pub progress: Mutex<String>,
    /// The cards calls streamed while running.
    pub cards: Mutex<Vec<ToolCard>>,
    /// Extra environment for the commands calls run.
    pub env: Vec<(String, String)>,
    /// Declared ownership globs enforced on write/edit/bash calls in tests.
    pub owns: Vec<String>,
    /// Additional narrowing ownership globs enforced alongside `owns`.
    pub owns_narrow: Vec<String>,
}

impl ToolUi for Harness {
    fn ask(&self, questions: Vec<AskQuestion>) -> Option<Vec<AskAnswer>> {
        self.asked.lock().unwrap().extend(questions);
        self.answers.clone()
    }
}

impl Harness {
    pub fn new() -> Self {
        let unique = format!(
            "dove-agent-tools-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos()
        );
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let base = super::util::canonical_key(&base);
        let root = base.join(&unique);
        // Outside the workspace, so listings never show it.
        let artifacts = base.join(format!("{unique}-artifacts"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&artifacts).unwrap();
        Self {
            root,
            artifacts,
            store: EditStore::new(),
            checks: CheckRuns::default(),
            abort: AbortSignal::default(),
            answers: None,
            asked: Mutex::new(Vec::new()),
            progress: Mutex::new(String::new()),
            cards: Mutex::new(Vec::new()),
            env: Vec::new(),
            owns: Vec::new(),
            owns_narrow: Vec::new(),
        }
    }

    /// A context whose progress output and cards are dropped.
    pub fn cx(&self) -> ToolCx<'_> {
        self.cx_as(None)
    }

    /// A context acting as `agent` (`None` for the lead agent) whose progress
    /// output and cards are dropped.
    pub fn cx_as<'a>(&'a self, agent: Option<&'a str>) -> ToolCx<'a> {
        fn ignore(_: &str) {}
        fn no_card(_: ToolCard) {}
        self.cx_with(agent, None, &ignore, &no_card)
    }

    fn cx_with<'a>(
        &'a self,
        agent: Option<&'a str>,
        spawner: Option<&'a dyn SubagentSpawner>,
        progress: &'a (dyn Fn(&str) + Sync),
        card: &'a (dyn Fn(ToolCard) + Sync),
    ) -> ToolCx<'a> {
        ToolCx {
            cwd: &self.root,
            call_id: "call-test",
            item_id: "dove-tool-test",
            agent,
            abort: &self.abort,
            progress,
            card,
            snapshots: &self.store,
            ui: self,
            spawner,
            artifacts_dir: &self.artifacts,
            agent_dir: &self.artifacts,
            env: &self.env,
            scratch: None,
            after: None,
            checks: &self.checks,
            commit_check: None,
            owns: &self.owns,
            owns_narrow: &self.owns_narrow,
        }
    }

    pub fn run_with_commit_check(
        &self,
        tool: &dyn Tool,
        args: Json,
        commit_check: &(dyn Fn(&[super::edit::Preview]) -> Result<(), String> + Sync),
    ) -> ToolOutput {
        let progress = |chunk: &str| self.progress.lock().unwrap().push_str(chunk);
        let card = |card: ToolCard| self.cards.lock().unwrap().push(card);
        let cx = ToolCx { commit_check: Some(commit_check), ..self.cx_with(None, None, &progress, &card) };
        tool.run(args, &cx)
    }

    pub fn run(&self, tool: &dyn Tool, args: Json) -> ToolOutput {
        self.run_as(None, tool, args)
    }

    pub fn run_as(&self, agent: Option<&str>, tool: &dyn Tool, args: Json) -> ToolOutput {
        let progress = |chunk: &str| self.progress.lock().unwrap().push_str(chunk);
        let card = |card: ToolCard| self.cards.lock().unwrap().push(card);
        tool.run(args, &self.cx_with(agent, None, &progress, &card))
    }

    pub fn run_with_spawner(&self, tool: &dyn Tool, spawner: &dyn SubagentSpawner, args: Json) -> ToolOutput {
        let progress = |chunk: &str| self.progress.lock().unwrap().push_str(chunk);
        let card = |card: ToolCard| self.cards.lock().unwrap().push(card);
        tool.run(args, &self.cx_with(None, Some(spawner), &progress, &card))
    }

    /// The first text block.
    pub fn text(&self, output: &ToolOutput) -> String {
        output
            .content
            .iter()
            .find_map(|content| match content {
                Content::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    pub fn write_file(&self, relative: &str, text: &str) {
        self.write_bytes(relative, text.as_bytes());
    }

    pub fn write_bytes(&self, relative: &str, bytes: &[u8]) {
        let path = self.path(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    pub fn read_file(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative)).unwrap()
    }

    pub fn exists(&self, relative: &str) -> bool {
        Path::new(&self.path(relative)).exists()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
        let _ = std::fs::remove_dir_all(&self.artifacts);
    }
}
