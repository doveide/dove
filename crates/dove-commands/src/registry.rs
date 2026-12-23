//! UI-agnostic command metadata, alias resolution, search, and headless execution.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use dove_types::CommandId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Logical category a command belongs to in the palette and shortcut settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandGroup {
    View,
    File,
    Editor,
    Agents,
    Build,
    Git,
    Blocks,
    Vim,
    Task,
}

impl CommandGroup {
    /// Human-readable group label shown in the command palette and settings.
    pub fn label(self) -> &'static str {
        match self {
            Self::View => "View",
            Self::File => "File",
            Self::Editor => "Editor",
            Self::Agents => "Agents",
            Self::Build => "Build",
            Self::Git => "Git",
            Self::Blocks => "Panes",
            Self::Vim => "Vim",
            Self::Task => "Task",
        }
    }
}

/// Metadata describing an invokable command.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommandDescriptor {
    pub id: CommandId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub group: CommandGroup,
    #[serde(default)]
    pub accepts_args: bool,
    #[serde(default)]
    pub works_without_project: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_context: Option<String>,
}

impl CommandDescriptor {
    pub fn new(id: impl Into<CommandId>, title: impl Into<String>, group: CommandGroup) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            detail: None,
            group,
            accepts_args: false,
            works_without_project: false,
            default_context: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_args(mut self) -> Self {
        self.accepts_args = true;
        self
    }

    pub fn works_without_project(mut self, yes: bool) -> Self {
        self.works_without_project = yes;
        self
    }

    pub fn with_default_context(mut self, context: impl Into<String>) -> Self {
        self.default_context = Some(context.into());
        self
    }
}

/// A command invocation request carrying optional JSON arguments.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandInvocation {
    pub id: CommandId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

impl CommandInvocation {
    pub fn new(id: impl Into<CommandId>) -> Self {
        Self { id: id.into(), args: None }
    }

    pub fn with_args(id: impl Into<CommandId>, args: Value) -> Self {
        Self { id: id.into(), args: Some(args) }
    }
}

/// Result returned by a headless [`CommandHandler`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CommandOutcome {
    Handled,
    Value(Value),
    Ignored,
}

/// Error returned when looking up or executing a command headlessly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandError {
    UnknownCommand(CommandId),
    NoHandler(CommandId),
    InvalidArgs { id: CommandId, message: String },
    ExecutionFailed { id: CommandId, message: String },
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand(id) => write!(f, "unknown command: {id}"),
            Self::NoHandler(id) => write!(f, "no headless handler registered for command: {id}"),
            Self::InvalidArgs { id, message } => write!(f, "invalid arguments for {id}: {message}"),
            Self::ExecutionFailed { id, message } => write!(f, "command {id} failed: {message}"),
        }
    }
}

impl std::error::Error for CommandError {}

/// Pure, UI-free command handler executed by [`CommandRegistry::execute`].
pub trait CommandHandler: Send + Sync + 'static {
    fn execute(&self, invocation: &CommandInvocation) -> Result<CommandOutcome, CommandError>;
}

impl<F> CommandHandler for F
where
    F: Fn(&CommandInvocation) -> Result<CommandOutcome, CommandError> + Send + Sync + 'static,
{
    fn execute(&self, invocation: &CommandInvocation) -> Result<CommandOutcome, CommandError> {
        self(invocation)
    }
}

/// Central registry of dove commands, compatibility aliases, and headless handlers.
#[derive(Default)]
pub struct CommandRegistry {
    descriptors: Vec<CommandDescriptor>,
    index: HashMap<CommandId, usize>,
    aliases: HashMap<CommandId, CommandId>,
    handlers: HashMap<CommandId, Arc<dyn CommandHandler>>,
}

impl fmt::Debug for CommandRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandRegistry")
            .field("commands", &self.descriptors.len())
            .field("aliases", &self.aliases.len())
            .field("handlers", &self.handlers.len())
            .finish()
    }
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.descriptors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.descriptors.is_empty()
    }

    /// Register or replace a [`CommandDescriptor`].
    pub fn register(&mut self, descriptor: CommandDescriptor) {
        if let Some(&pos) = self.index.get(&descriptor.id) {
            self.descriptors[pos] = descriptor;
        } else {
            let pos = self.descriptors.len();
            self.index.insert(descriptor.id.clone(), pos);
            self.descriptors.push(descriptor);
        }
    }

    /// Register an alias pointing `alias` to a canonical `target` [`CommandId`].
    pub fn register_alias(&mut self, alias: impl Into<CommandId>, target: impl Into<CommandId>) {
        let alias = alias.into();
        let target = target.into();
        if alias != target {
            self.aliases.insert(alias, target);
        }
    }

    /// Register a pure [`CommandHandler`] for headless execution of `id`.
    pub fn register_handler<H: CommandHandler>(&mut self, id: impl Into<CommandId>, handler: H) {
        let id = id.into();
        let canonical = self.resolve_id(&id).clone();
        self.handlers.insert(canonical, Arc::new(handler));
    }

    /// Resolve an alias chain to its canonical [`CommandId`] (cycle-safe).
    pub fn resolve_id<'a>(&'a self, id: &'a CommandId) -> &'a CommandId {
        let mut current = id;
        for _ in 0..16 {
            match self.aliases.get(current) {
                Some(next) if next != current => current = next,
                _ => break,
            }
        }
        current
    }

    /// Look up a command descriptor by exact ID or alias.
    pub fn get(&self, id: &CommandId) -> Option<&CommandDescriptor> {
        let canonical = self.resolve_id(id);
        self.index.get(canonical).map(|&pos| &self.descriptors[pos])
    }

    /// Whether `id` (or its alias target) is registered.
    pub fn contains(&self, id: &CommandId) -> bool {
        self.get(id).is_some()
    }

    /// All registered command descriptors in registration order.
    pub fn all(&self) -> &[CommandDescriptor] {
        &self.descriptors
    }

    /// Sorted list of all canonical command IDs (useful for JSON Schema dynamic enums).
    pub fn command_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.descriptors.iter().map(|d| d.id.0.clone()).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// List all commands in `group`, preserving registration order.
    pub fn by_group(&self, group: CommandGroup) -> Vec<&CommandDescriptor> {
        self.descriptors.iter().filter(|d| d.group == group).collect()
    }

    /// Search commands by case-insensitive substring and fuzzy subsequence matching.
    ///
    /// Empty queries return all registered descriptors in registration order.
    pub fn search(&self, query: &str) -> Vec<&CommandDescriptor> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.descriptors.iter().collect();
        }
        let needle = trimmed.to_ascii_lowercase();
        let mut scored: Vec<(i32, usize, &CommandDescriptor)> = self
            .descriptors
            .iter()
            .enumerate()
            .filter_map(|(pos, desc)| score_descriptor(desc, &needle).map(|score| (score, pos, desc)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, desc)| desc).collect()
    }

    /// Execute `invocation` headlessly using the registered [`CommandHandler`].
    pub fn execute(&self, invocation: &CommandInvocation) -> Result<CommandOutcome, CommandError> {
        let canonical = self.resolve_id(&invocation.id).clone();
        if !self.index.contains_key(&canonical) && !self.handlers.contains_key(&canonical) {
            return Err(CommandError::UnknownCommand(invocation.id.clone()));
        }
        let Some(handler) = self.handlers.get(&canonical) else {
            return Err(CommandError::NoHandler(canonical));
        };
        let resolved_invocation = CommandInvocation { id: canonical, args: invocation.args.clone() };
        handler.execute(&resolved_invocation)
    }
}

fn score_descriptor(desc: &CommandDescriptor, needle: &str) -> Option<i32> {
    let title = desc.title.to_ascii_lowercase();
    let id = desc.id.as_str().to_ascii_lowercase();
    let group = desc.group.label().to_ascii_lowercase();
    let detail = desc.detail.as_deref().map(str::to_ascii_lowercase);

    let mut best: Option<i32> = None;
    let mut consider = |candidate: Option<i32>| {
        if let Some(score) = candidate {
            best = Some(best.map_or(score, |prev| prev.max(score)));
        }
    };

    consider(score_field(&title, needle, 100));
    consider(score_field(&id, needle, 80));
    consider(score_field(&group, needle, 40));
    if let Some(detail) = &detail {
        consider(score_field(detail, needle, 20));
    }
    best
}

fn score_field(haystack: &str, needle: &str, base: i32) -> Option<i32> {
    if haystack == needle {
        return Some(base + 1000);
    }
    if haystack.starts_with(needle) {
        return Some(base + 500 - (haystack.len() as i32).min(200));
    }
    if let Some(pos) = haystack.find(needle) {
        let boundary_bonus = if pos == 0 || !haystack.as_bytes()[pos - 1].is_ascii_alphanumeric() { 100 } else { 0 };
        return Some(base + 250 + boundary_bonus - (pos as i32).min(150));
    }
    // Ordered subsequence fuzzy match (case-insensitive ASCII/Unicode chars).
    let mut n_iter = needle.chars();
    let mut wanted = n_iter.next()?;
    let mut consecutive = 0_i32;
    let mut bonus = 0_i32;
    let mut last_match_ix: Option<usize> = None;
    for (ix, ch) in haystack.chars().enumerate() {
        if ch == wanted {
            if last_match_ix.is_some_and(|prev| prev + 1 == ix) {
                consecutive += 1;
                bonus += 12 * consecutive;
            } else {
                consecutive = 0;
                bonus += 5;
            }
            last_match_ix = Some(ix);
            match n_iter.next() {
                Some(next) => wanted = next,
                None => return Some(base + bonus - (haystack.len() as i32).min(100)),
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn register_alias_group_and_search() {
        let mut reg = CommandRegistry::new();
        reg.register(
            CommandDescriptor::new("dove::OpenSettings", "Settings", CommandGroup::View)
                .with_detail("theme, material, navigation")
                .works_without_project(true),
        );
        reg.register(CommandDescriptor::new("dove::SaveFile", "Save file", CommandGroup::File));
        reg.register(CommandDescriptor::new("dove::SplitRight", "Terminal: split right", CommandGroup::Blocks));
        reg.register_alias("workspace::OpenSettings", "dove::OpenSettings");
        reg.register_alias("settings", "workspace::OpenSettings");

        assert_eq!(reg.len(), 3);
        assert_eq!(reg.get(&CommandId::from("settings")).unwrap().id, CommandId::from("dove::OpenSettings"));
        assert_eq!(reg.by_group(CommandGroup::File).len(), 1);
        assert_eq!(reg.command_ids(), vec!["dove::OpenSettings", "dove::SaveFile", "dove::SplitRight"]);

        // Exact/prefix beats fuzzy.
        let hits = reg.search("save");
        assert_eq!(hits[0].id, CommandId::from("dove::SaveFile"));

        // Fuzzy subsequence match finds "Terminal: split right".
        let fuzzy = reg.search("tsr");
        assert!(fuzzy.iter().any(|d| d.id == CommandId::from("dove::SplitRight")));
    }

    #[test]
    fn headless_command_execution_and_errors() {
        let mut reg = CommandRegistry::new();
        reg.register(CommandDescriptor::new("dove::SelectTheme", "Select theme", CommandGroup::View).with_args());
        reg.register(CommandDescriptor::new("dove::NoOp", "No op", CommandGroup::View));
        reg.register_alias("theme::select", "dove::SelectTheme");

        let count = Arc::new(AtomicUsize::new(0));
        let count_ref = Arc::clone(&count);
        reg.register_handler("dove::SelectTheme", move |inv: &CommandInvocation| {
            count_ref.fetch_add(1, Ordering::SeqCst);
            let theme = inv
                .args
                .as_ref()
                .and_then(|v| v.get("theme"))
                .and_then(Value::as_str)
                .ok_or_else(|| CommandError::InvalidArgs { id: inv.id.clone(), message: "missing theme".into() })?;
            Ok(CommandOutcome::Value(serde_json::json!({ "applied": theme })))
        });

        // Execution via alias resolves to canonical handler.
        let out = reg.execute(&CommandInvocation::with_args("theme::select", serde_json::json!({ "theme": "dark" }))).unwrap();
        assert_eq!(out, CommandOutcome::Value(serde_json::json!({ "applied": "dark" })));
        assert_eq!(count.load(Ordering::SeqCst), 1);

        assert!(matches!(reg.execute(&CommandInvocation::new("dove::SelectTheme")), Err(CommandError::InvalidArgs { .. })));
        assert!(matches!(reg.execute(&CommandInvocation::new("dove::NoOp")), Err(CommandError::NoHandler(_))));
        assert!(matches!(reg.execute(&CommandInvocation::new("dove::Missing")), Err(CommandError::UnknownCommand(_))));
    }
}
