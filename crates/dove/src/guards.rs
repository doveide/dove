//! The guards the user has, as the UI shows them: one app-wide
//! [`GuardLibrary`] over `dove_agent::guards` (the catalog for the open
//! project, the settings, the stats in `guards.db`, the false alarms, the
//! guards suggested from the user's corrections). Settings › Guards, the
//! chat's guard chips and suggestion cards and the flow editor's Guards
//! sections read it and change guards through it; everything that touches
//! disk runs in the background and the library notifies when it is done.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agent::guards::{self as engine, Catalog, Guard, Sample, TestOutcome};
use dove_agents::{Detector, GuardId, GuardOrigin, GuardSource, GuardStats, GuardSuggestion};
use gpui_kit::*;

/// Where a suggested guard stands after the user acted on it here.
#[derive(Clone, Debug, PartialEq)]
pub enum Decided {
    Saving,
    Saved(PathBuf),
    Dismissed,
    Failed(SharedString),
}

pub struct GuardLibrary {
    /// The project the catalog is for (its `.dove/guards`).
    root: Option<PathBuf>,
    catalog: Catalog,
    stats: HashMap<GuardId, GuardStats>,
    /// Firings marked "this was wrong".
    false_alarms: HashSet<Arc<str>>,
    /// Firings whose false-alarm mark was looked up (or set) already.
    checked: HashSet<Arc<str>>,
    loaded: bool,
    /// The last thing that went wrong (a save, a toggle).
    error: Option<SharedString>,
    load: Option<Task<()>>,
    /// Suggested guards waiting for the user (the project's and personal).
    suggestions: Vec<GuardSuggestion>,
    /// What the user did with suggestions since they were read, by id.
    decided: HashMap<Arc<str>, Decided>,
    /// The suggestion the guard editor opens on next (Edit on a card).
    editing: Option<GuardSuggestion>,
    _writes: Vec<Task<()>>,
}

struct GlobalGuards(Entity<GuardLibrary>);

impl Global for GlobalGuards {}

impl GuardLibrary {
    /// The app's library, made (empty, loading nothing) on first use.
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<GlobalGuards>() {
            return global.0.clone();
        }
        let library = cx.new(|_| GuardLibrary {
            root: None,
            catalog: Catalog::default(),
            stats: HashMap::new(),
            false_alarms: HashSet::new(),
            checked: HashSet::new(),
            loaded: false,
            error: None,
            load: None,
            suggestions: Vec::new(),
            decided: HashMap::new(),
            editing: None,
            _writes: Vec::new(),
        });
        cx.set_global(GlobalGuards(library.clone()));
        library
    }

    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalGuards>().map(|global| global.0.clone())
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn stats(&self, id: &str) -> Option<&GuardStats> {
        self.stats.get(id)
    }

    pub fn guard(&self, id: &str) -> Option<&Guard> {
        engine::find(&self.catalog, id)
    }

    /// Read the catalog for `root` (the open project), the stats and the
    /// suggested guards again.
    pub fn reload(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        self.root = root.clone();
        let read = cx.background_executor().spawn(async move {
            let suggestions = engine::learn::suggestions(&agent_dir, root.as_deref());
            let cwd = root.unwrap_or_else(|| agent_dir.clone());
            (engine::catalog(&cwd, &agent_dir), engine::stats(&agent_dir), suggestions)
        });
        self.load = Some(cx.spawn(async move |this, cx| {
            let (catalog, stats, suggestions) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.catalog = catalog;
                this.stats = stats.into_iter().map(|stats| (stats.guard.clone(), stats)).collect();
                this.suggestions = suggestions;
                this.loaded = true;
                cx.notify();
            });
        }));
    }

    /// The suggested guards waiting for the user, newest first (those the
    /// user decided on here left out).
    pub fn suggestions(&self) -> impl Iterator<Item = &GuardSuggestion> {
        self.suggestions.iter().filter(|suggestion| !self.decided.contains_key(&suggestion.id))
    }

    /// What the user did with suggestion `id` here, if anything.
    pub fn decided(&self, id: &str) -> Option<&Decided> {
        self.decided.get(id)
    }

    /// Save `suggestion` as a guard file: in the project's `.dove/guards`,
    /// or the personal folder; as `edited` (id, text) when the user changed
    /// it in the editor.
    pub fn save_suggestion(
        &mut self,
        suggestion: &GuardSuggestion,
        personal: bool,
        edited: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<PathBuf>> {
        let id = suggestion.id.clone();
        let project = suggestion.cwd.clone().or_else(|| self.root.clone());
        self.decided.insert(id.clone(), Decided::Saving);
        cx.notify();
        let save = cx.background_executor().spawn(async move {
            let agent_dir = dove_agents::native::agent_dir().ok_or_else(|| anyhow::anyhow!("no configuration directory"))?;
            let dir = if personal {
                engine::personal_dir(&agent_dir)
            } else {
                let project = project.ok_or_else(|| anyhow::anyhow!("open a project to save a project guard"))?;
                engine::project_dirs(&project).into_iter().next().ok_or_else(|| anyhow::anyhow!("no project folder"))?
            };
            let edited = edited.as_ref().map(|(guard, text)| (guard.as_str(), text.as_str()));
            engine::learn::save_suggestion(&agent_dir, &id, &dir, edited)
        });
        let id = suggestion.id.clone();
        cx.spawn(async move |this, cx| {
            let result = save.await;
            let _ = this.update(cx, |this, cx| {
                let decided = match &result {
                    Ok(path) => Decided::Saved(path.clone()),
                    Err(error) => Decided::Failed(format!("{error:#}").into()),
                };
                this.decided.insert(id, decided);
                let root = this.root.clone();
                this.reload(root, cx);
            });
            result
        })
    }

    /// Dismiss suggestion `id`: it won't come back for its correction.
    pub fn dismiss_suggestion(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        self.decided.insert(id.clone(), Decided::Dismissed);
        cx.notify();
        self.write(move |dir| engine::learn::dismiss_suggestion(dir, &id), cx);
    }

    /// Open the guard editor on `suggestion` (the next time Settings ›
    /// Guards shows).
    pub fn edit_suggestion(&mut self, suggestion: GuardSuggestion) {
        self.editing = Some(suggestion);
    }

    /// The suggestion the editor should open on, once.
    pub fn take_editing(&mut self) -> Option<GuardSuggestion> {
        self.editing.take()
    }

    /// Guards drafted from the user's corrections, or not.
    pub fn set_learning(&mut self, on: bool, cx: &mut Context<Self>) {
        self.catalog.learn = on;
        cx.notify();
        self.write(move |dir| engine::set_learning(dir, on), cx);
    }

    /// Mark backtest hit `hit` of guard `guard` helpful, a false alarm, or
    /// neither (its stats count it).
    pub fn mark_backtest_hit(&mut self, guard: GuardId, hit: String, verdict: Option<bool>, cx: &mut Context<Self>) {
        self.write(move |dir| engine::mark_backtest_hit(dir, &guard, &hit, verdict), cx);
    }

    /// Run `write` against the agent dir in the background, then reload.
    fn write(&mut self, write: impl FnOnce(&Path) -> anyhow::Result<()> + Send + 'static, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        let task = cx.background_executor().spawn(async move { write(&agent_dir) });
        self._writes.retain(|task| !task.is_ready());
        self._writes.push(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.error = result.err().map(|error| format!("{error:#}").into());
                let root = this.root.clone();
                this.reload(root, cx);
            });
        }));
    }

    /// Turn guard `id` on or off for every project.
    pub fn set_enabled(&mut self, id: GuardId, on: bool, cx: &mut Context<Self>) {
        if let Some(guard) = self.catalog.guards.iter_mut().find(|guard| guard.id == id) {
            guard.enabled = on;
        }
        cx.notify();
        self.write(move |dir| engine::set_enabled(dir, &id, on), cx);
    }

    /// Turn a built-in pack on or off.
    pub fn set_pack_enabled(&mut self, pack: Arc<str>, on: bool, cx: &mut Context<Self>) {
        if let Some(known) = self.catalog.packs.iter_mut().find(|known| known.id == pack) {
            known.enabled = on;
        }
        cx.notify();
        self.write(move |dir| engine::set_pack_enabled(dir, &pack, on), cx);
    }

    /// Guards at all.
    pub fn set_all_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.catalog.enabled = on;
        cx.notify();
        self.write(move |dir| engine::set_guards_enabled(dir, on), cx);
    }

    /// Save guard `id` as `text` in `dir` (a guards folder); the path, or
    /// why it can't be saved.
    pub fn save(&mut self, dir: PathBuf, id: String, text: String, cx: &mut Context<Self>) -> Task<anyhow::Result<PathBuf>> {
        let task = cx.background_executor().spawn(async move { engine::save_guard(&dir, &id, &text) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let root = this.root.clone();
                this.reload(root, cx);
            });
            result
        })
    }

    /// Delete a guard file.
    pub fn delete(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.write(move |_| engine::delete_guard(&path), cx);
    }

    /// Look up which of `firings` were marked false alarms (once each).
    pub fn check(&mut self, firings: impl IntoIterator<Item = Arc<str>>, cx: &mut Context<Self>) {
        let ids: Vec<Arc<str>> = firings.into_iter().filter(|id| self.checked.insert(id.clone())).collect();
        if ids.is_empty() {
            return;
        }
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        let task = cx.background_executor().spawn(async move {
            ids.into_iter().filter(|id| engine::is_false_alarm(&agent_dir, id)).collect::<Vec<_>>()
        });
        self._writes.retain(|task| !task.is_ready());
        self._writes.push(cx.spawn(async move |this, cx| {
            let wrong = task.await;
            if !wrong.is_empty() {
                let _ = this.update(cx, |this, cx| {
                    this.false_alarms.extend(wrong);
                    cx.notify();
                });
            }
        }));
    }

    /// Mark firing `id` a false alarm ("This was wrong"), or take it back.
    pub fn set_false_alarm(&mut self, id: Arc<str>, wrong: bool, cx: &mut Context<Self>) {
        self.checked.insert(id.clone());
        if wrong {
            self.false_alarms.insert(id.clone());
        } else {
            self.false_alarms.remove(&id);
        }
        cx.notify();
        self.write(move |dir| engine::mark_false_alarm(dir, &id, wrong), cx);
    }

    pub fn is_false_alarm(&self, id: &str) -> bool {
        self.false_alarms.contains(id)
    }
}

/// Whether firing `id` was marked a false alarm.
pub fn is_false_alarm(id: &str, cx: &App) -> bool {
    GuardLibrary::try_global(cx).is_some_and(|library| library.read(cx).is_false_alarm(id))
}

/// Mark firing `id` a false alarm.
pub fn mark_false_alarm(id: Arc<str>, cx: &mut App) {
    GuardLibrary::global(cx).update(cx, |library, cx| library.set_false_alarm(id, true, cx));
}

/// A built-in pack's name ("Behaviour"), from its id.
pub fn pack_title(pack: &str) -> String {
    engine::packs::PACKS.iter().find(|known| known.id == pack).map_or_else(|| pack.to_owned(), |known| known.name.to_owned())
}

/// What a behaviour detector watches, as a sentence start.
pub fn detector_title(detector: Detector) -> &'static str {
    match detector {
        Detector::SameCall => "The same call with the same arguments and the same result, again",
        Detector::SameFailure => "The same command failing with the same error",
        Detector::EditOscillation => "An edit going back to what it replaced",
        Detector::Reread => "The same lines read again with no edit between",
        Detector::NoProgress => "Steps with no new change and nothing new learned",
        Detector::SpendVelocity => "Spend spiking",
        Detector::TestWeakening => "Tests deleted, skipped or loosened",
        Detector::OutOfScope => "Edits outside its task or tree, or to generated files",
        Detector::ToolCallAsText => "A tool call written as text instead of made",
        Detector::UnknownTool => "A call to a tool that doesn't exist",
        Detector::DroppedPlan => "Its plan dropped on a long run",
        Detector::TeamOverlap => "Teammate's change",
    }
}

/// "Pattern", "Behaviour", "Judge".
pub fn kind_title(kind: dove_agents::GuardKind) -> &'static str {
    match kind {
        dove_agents::GuardKind::Pattern => "Pattern",
        dove_agents::GuardKind::Behaviour => "Behaviour",
        dove_agents::GuardKind::Judge => "Judge",
    }
}

/// "nudge, then pause" for a ladder.
pub fn ladder_text(guard: &Guard) -> String {
    let steps: Vec<&str> = guard
        .ladder
        .iter()
        .map(|step| match step {
            dove_agents::GuardResponse::Nudge => "nudge",
            dove_agents::GuardResponse::Rewind => "rewind",
            dove_agents::GuardResponse::Pause => "pause",
        })
        .collect();
    steps.join(", then ")
}

/// Parse `text` as guard `id` and test it against `sample`: the guard, or
/// why the text isn't one.
pub fn try_guard(id: &str, text: &str, sample: &Sample) -> Result<(Guard, TestOutcome), String> {
    let source = GuardSource { origin: GuardOrigin::Project, pack: None, path: None };
    let guard = engine::parse_guard(id, text, source)?;
    let outcome = engine::test(&guard, sample);
    Ok((guard, outcome))
}

/// The scope tokens of guard file `text` (empty if it doesn't parse).
pub fn scope_of(text: &str) -> Vec<String> {
    let source = GuardSource { origin: GuardOrigin::Project, pack: None, path: None };
    engine::parse_guard("guard", text, source).map(|guard| guard.scope).unwrap_or_default()
}

/// What the live test starts on for a guard with these `scope` tokens: the
/// stream it watches, and for a tool scope its first tool and a path its
/// glob accepts. A `bash` guard tests a bash call, not an edit of `src/lib.rs`.
pub fn test_defaults(scope: &[String]) -> (dove_agents::GuardStream, String, String) {
    use dove_agents::GuardStream;
    let tool_scope = scope.iter().find_map(|token| {
        let token = token.trim();
        let rest = token.strip_prefix("tool:").or_else(|| token.strip_prefix("toolcall:")).unwrap_or(token);
        if matches!(rest, "text" | "thinking" | "tool" | "toolcall") || rest.is_empty() {
            return None;
        }
        let (name, glob) = match rest.split_once('(') {
            Some((name, glob)) => (name.trim(), glob.trim_end_matches(')').trim()),
            None => (rest, ""),
        };
        Some((name.to_owned(), example_path(glob)))
    });
    if let Some((tool, path)) = tool_scope {
        return (GuardStream::Tool, tool, path);
    }
    let only = |want: &str| !scope.is_empty() && scope.iter().all(|token| token.trim() == want);
    if only("thinking") {
        (GuardStream::Thinking, String::new(), String::new())
    } else if only("text") {
        (GuardStream::Text, String::new(), String::new())
    } else {
        (GuardStream::Tool, "edit".into(), "src/lib.rs".into())
    }
}

/// A path `glob` accepts: `*.ts` → `src/main.ts`, `src/**/*.rs` →
/// `src/main.rs`, no glob → none.
fn example_path(glob: &str) -> String {
    let glob = glob.split(',').next().unwrap_or_default().trim();
    if glob.is_empty() {
        return String::new();
    }
    let (dir, file) = glob.rsplit_once('/').unwrap_or(("", glob));
    let dir = dir.split('/').filter(|part| !part.contains('*')).collect::<Vec<_>>().join("/");
    let file = match file.strip_prefix('*') {
        Some(ext) if !ext.contains('*') => format!("main{ext}"),
        _ if !file.contains('*') => file.to_owned(),
        _ => "main.txt".to_owned(),
    };
    let dir = if dir.is_empty() && file.starts_with("main") { "src".to_owned() } else { dir };
    if dir.is_empty() { file } else { format!("{dir}/{file}") }
}

/// The text a new guard starts from.
pub const NEW_GUARD: &str = "---\ndescription: \"\"\nkind: pattern\ncondition:\n  - \"\"\nscope:\n  - tool\nladder: [rewind, pause]\n---\n";

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agents::GuardStream;

    use super::test_defaults;

    fn defaults(scope: &[&str]) -> (GuardStream, String, String) {
        test_defaults(&scope.iter().map(|token| token.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn the_live_test_starts_inside_the_guards_scope() {
        assert_eq!(defaults(&["tool:bash"]), (GuardStream::Tool, "bash".into(), String::new()));
        assert_eq!(defaults(&["tool:edit(*.ts)", "tool:write(*.ts)"]), (GuardStream::Tool, "edit".into(), "src/main.ts".into()));
        assert_eq!(defaults(&["tool:write(crates/**/*.rs)"]), (GuardStream::Tool, "write".into(), "crates/main.rs".into()));
        assert_eq!(defaults(&["bash"]), (GuardStream::Tool, "bash".into(), String::new()));
        assert_eq!(defaults(&["thinking"]), (GuardStream::Thinking, String::new(), String::new()));
        assert_eq!(defaults(&["text"]), (GuardStream::Text, String::new(), String::new()));
        // Unscoped (text and every tool): an edit, as before.
        assert_eq!(defaults(&[]), (GuardStream::Tool, "edit".into(), "src/lib.rs".into()));
        assert_eq!(defaults(&["text", "tool"]), (GuardStream::Tool, "edit".into(), "src/lib.rs".into()));
    }
}
