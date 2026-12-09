//! The AI suggestion while typing ("Typing: completions and AI
//! suggestion"): once typing pauses at the end of a line, the code around
//! the cursor goes to the model, and its answer shows after the caret as
//! ghost text with "Tab accept".

use std::time::Duration;

use dove_lsp::lsp_types as lsp;
use gpui_kit::component::{Rope, input::RopeExt as _};
use gpui_kit::*;

/// How long typing must pause before the model is asked (Settings ›
/// Editor › Wait before suggesting).
pub(super) fn debounce() -> Duration {
    Duration::from_millis(crate::settings::store::get::<u64>("editor.suggest_delay", None).min(5_000))
}
/// The model asked: the one Settings › AI and models gives suggestions, else
/// the one picked for the app's one-shot AI actions; never the lead's
/// (`native::suggest`).
const ROLE: &str = "suggestions,runner";
/// Lines of code before and after the cursor the model sees.
const LINES_BEFORE: usize = 60;
const LINES_AFTER: usize = 20;
/// The longest suggestion shown, in lines.
const MAX_LINES: usize = 8;
const CURSOR: &str = "<CURSOR>";

const SYSTEM: &str = "You complete code at the cursor, marked <CURSOR>. Answer with only the text to insert there: \
no explanation, no code fences, nothing already written before or after the cursor. Finish the line, or add at most a \
few lines that obviously come next. When nothing useful comes next, answer with nothing.";

/// What the model is asked at byte `offset` of `text`: the code around
/// it with the cursor marked. `None` where no suggestion is wanted: in the
/// middle of a line, or on a blank line that doesn't follow code (a fresh
/// line under code, as Enter leaves it, is asked about).
pub(super) fn prompt(text: &str, offset: usize, language: &str) -> Option<String> {
    let offset = offset.min(text.len());
    let line_start = text[..offset].rfind('\n').map_or(0, |ix| ix + 1);
    let line_end = text[offset..].find('\n').map_or(text.len(), |ix| offset + ix);
    let typed = &text[line_start..offset];
    let rest = &text[offset..line_end];
    let above = text[..line_start.saturating_sub(1)].rsplit('\n').next().unwrap_or("");
    let fresh = line_start > 0 && rest.trim().is_empty() && !above.trim().is_empty();
    // Only at the end of what is typed: closing brackets and spaces may
    // follow, as auto-closing leaves them.
    if (typed.trim().is_empty() && !fresh) || !rest.chars().all(|c| c.is_whitespace() || matches!(c, ')' | ']' | '}' | ';' | '"' | '\'')) {
        return None;
    }
    let before_start = nth_line_start_back(text, line_start, LINES_BEFORE);
    let after_end = nth_line_end_forward(text, line_end, LINES_AFTER);
    Some(format!("Language: {language}\n\n{}{CURSOR}{}", &text[before_start..offset], &text[offset..after_end]))
}

/// The start of the line `count` lines above the one starting at `start`.
fn nth_line_start_back(text: &str, start: usize, count: usize) -> usize {
    let mut at = start;
    for _ in 0..count {
        if at == 0 {
            break;
        }
        at = text[..at - 1].rfind('\n').map_or(0, |ix| ix + 1);
    }
    at
}

/// The end of the line `count` lines below the one ending at `end`.
fn nth_line_end_forward(text: &str, end: usize, count: usize) -> usize {
    let mut at = end;
    for _ in 0..count {
        if at >= text.len() {
            break;
        }
        at = text[at + 1..].find('\n').map_or(text.len(), |ix| at + 1 + ix);
    }
    at
}

/// The model's answer as the text to insert: fences and the cursor mark
/// taken off, what already follows the cursor not repeated, at most
/// [`MAX_LINES`] lines. `None` when nothing is left.
pub(super) fn clean(answer: &str, after: &str) -> Option<String> {
    let mut lines: Vec<&str> = answer.lines().collect();
    if lines.first().is_some_and(|line| line.trim_start().starts_with("```")) {
        lines.remove(0);
        if let Some(end) = lines.iter().rposition(|line| line.trim_start().starts_with("```")) {
            lines.truncate(end);
        }
    }
    lines.truncate(MAX_LINES);
    let mut text = lines.join("\n").replace(CURSOR, "");
    let text_end = text.trim_end().len();
    text.truncate(text_end);
    // The closing the line already has ("})") stays where it is.
    let after = after.trim();
    if !after.is_empty() && text.ends_with(after) {
        text.truncate(text.len() - after.len());
    }
    (!text.trim().is_empty()).then_some(text)
}

/// Files suggestions are off in (Settings › Editor › Suggestions › Off in):
/// language names ("Markdown") or globs (".env files" is `.env*`).
pub const OFF_IN: &str = "editor.suggestions_off_in";

/// Until when suggestions are paused ("Pause for 1 hour").
#[derive(Default)]
struct Paused(Option<std::time::Instant>);

impl Global for Paused {}

/// Pause suggestions for `how_long`, or (`None`) go on now.
pub fn pause(how_long: Option<Duration>, cx: &mut App) {
    cx.set_global(Paused(how_long.map(|how_long| std::time::Instant::now() + how_long)));
}

/// Until when suggestions are paused, while they are.
pub fn paused_until(cx: &App) -> Option<std::time::Instant> {
    cx.try_global::<Paused>().and_then(|paused| paused.0).filter(|until| std::time::Instant::now() < *until)
}

/// Whether suggestions are paused now.
pub fn paused(cx: &App) -> bool {
    paused_until(cx).is_some()
}

/// Whether `path` is one suggestions are off in: an entry names its
/// language (`language`, any case) or is a glob of its name or path.
pub fn off_in(path: &std::path::Path, language: &str, entries: &[String]) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let full = path.to_string_lossy().replace('\\', "/");
    entries.iter().map(|entry| entry.trim()).filter(|entry| !entry.is_empty()).any(|entry| {
        if entry.eq_ignore_ascii_case(language) {
            return true;
        }
        let entry = entry.strip_suffix(" files").map_or_else(|| entry.to_owned(), |stem| format!("{stem}*"));
        globset::Glob::new(&entry).ok().map(|glob| glob.compile_matcher()).is_some_and(|glob| glob.is_match(&name) || glob.is_match(&full))
    })
}

/// Whether a suggestion is wanted on 0-based `row` of `path`: suggestions
/// on, not paused, no limit reached that pauses agents, not off in the
/// file, the file not in "Never send these files", and no agent changing
/// the line.
fn wanted(path: &std::path::Path, row: usize, cx: &mut App) -> bool {
    if !crate::settings::store::get::<bool>("editor.ai_suggestions", None)
        || paused(cx)
        || crate::tasks::budget::pausing(cx)
        || crate::ai::never_send(None, path)
    {
        return false;
    }
    let entries = crate::settings::store::get::<Vec<String>>(OFF_IN, None);
    if off_in(path, crate::panes::language_label(crate::panes::language_for(path)), &entries) {
        return false;
    }
    crate::panes::file::agent_editing_line(path, row, cx).is_none()
}

/// The suggesting model's name as the hint shows it after "Esc dismiss"
/// ("DeepSeek V4.1 Flash"; "qwen3-coder on this computer" for a local
/// one), or `None` when no model is set up. Read again whenever the roles
/// are (a model picked for suggestions or the runner, a provider
/// connected), once the runtime's config holds the pick.
#[derive(Default)]
pub struct ModelLabel(pub Option<SharedString>);

impl Global for ModelLabel {}

/// Keep [`ModelLabel`] current.
pub fn init(cx: &mut App) {
    refresh_label(cx);
    cx.observe_global::<crate::ai::models::Roles>(refresh_label).detach();
}

/// Read the label off the UI thread; of reads that overlap, only the last
/// one asked lands.
fn refresh_label(cx: &mut App) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed) + 1;
    let read = cx.background_executor().spawn(async { model_label() });
    cx.spawn(async move |cx| {
        let label = read.await.map(SharedString::from);
        cx.update(|cx| {
            let current = cx.try_global::<ModelLabel>().is_some_and(|old| old.0 == label);
            if ASKED.load(Ordering::Relaxed) == asked && !current {
                cx.set_global(ModelLabel(label));
            }
        });
    })
    .detach();
}

/// The model [`suggest`] asks, by name. Blocking.
fn model_label() -> Option<String> {
    let model = dove_agents::native::assigned_model_for(ROLE).ok()?;
    let local = ["ollama", "lmstudio", "lm-studio", "llama"].iter().any(|local| model.provider.to_ascii_lowercase().contains(local));
    Some(if local { format!("{} on this computer", model.name) } else { model.name.to_string() })
}

/// Ask the model for the suggestion at `offset` of `text` (`path`'s). An
/// answer that fails (no model set up, offline) shows nothing; so does a
/// file suggestions are off in, a pause, and lines an agent is changing.
/// The editor drops the task on the next keystroke, which stops the
/// request.
pub(super) fn suggest(
    text: &Rope,
    offset: usize,
    language: &'static str,
    path: &std::path::Path,
    cx: &mut App,
) -> Task<anyhow::Result<lsp::InlineCompletionResponse>> {
    let none = || lsp::InlineCompletionResponse::Array(Vec::new());
    if !wanted(path, text.offset_to_point(offset.min(text.len())).row, cx) {
        return Task::ready(Ok(none()));
    }
    let source = text.to_string();
    let Some(question) = prompt(&source, offset, language) else {
        return Task::ready(Ok(none()));
    };
    let row = text.offset_to_point(offset.min(text.len())).row;
    let after = text.slice(offset.min(text.len())..text.line_end_offset(row)).to_string();
    let abort = dove_llm::AbortSignal::default();
    let asked = abort.clone();
    let answer = cx.background_executor().spawn(async move { dove_agents::native::suggest(ROLE, SYSTEM, &question, asked) });
    let stop = StopOnDrop(abort);
    cx.background_executor().spawn(async move {
        let _stop = stop;
        let answer = match answer.await {
            Ok(answer) => answer,
            Err(err) => {
                log::debug!("AI suggestion: {err:#}");
                return Ok(none());
            }
        };
        Ok(match clean(&answer, &after) {
            Some(insert_text) => lsp::InlineCompletionResponse::Array(vec![lsp::InlineCompletionItem {
                insert_text,
                filter_text: None,
                range: None,
                command: None,
                insert_text_format: None,
            }]),
            None => none(),
        })
    })
}

/// Stops a suggestion's request once the task waiting for it is dropped:
/// the blocking request runs on, on a thread of its own, until told.
struct StopOnDrop(dove_llm::AbortSignal);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::{StopOnDrop, clean, off_in, prompt};
    use std::path::Path;

    #[test]
    fn suggestions_are_off_in_named_languages_and_globbed_files() {
        let entries = ["Markdown".to_owned(), ".env files".to_owned(), "**/secrets/**".to_owned()];
        assert!(off_in(Path::new("C:/p/README.md"), "markdown", &entries));
        assert!(off_in(Path::new("C:/p/.env.local"), "plaintext", &entries));
        assert!(off_in(Path::new("C:/p/secrets/key.rs"), "rust", &entries));
        assert!(!off_in(Path::new("C:/p/src/main.rs"), "rust", &entries));
        assert!(!off_in(Path::new("C:/p/src/main.rs"), "rust", &[]));
    }

    #[test]
    fn asks_only_at_the_end_of_what_is_typed() {
        let text = "fn main() {\n    let task = cx.sp\n}\n";
        let at = text.find("cx.sp").unwrap() + 5;
        let asked = prompt(text, at, "rust").unwrap();
        assert!(asked.contains("let task = cx.sp<CURSOR>\n}"), "{asked}");
        // Mid-word, mid-line, or on a blank line under nothing: nothing.
        assert_eq!(prompt(text, at - 2, "rust"), None);
        assert_eq!(prompt("    \n", 4, "rust"), None);
        assert_eq!(prompt("a\n\n    \n", 6, "rust"), None);
        // A fresh line under code, as Enter leaves it: asked.
        let fresh = "fn wait(&self) -> u64 {\n    \n}\n";
        assert!(prompt(fresh, fresh.find("    \n").unwrap() + 4, "rust").unwrap().contains("{\n    <CURSOR>\n}"));
        // Auto-closed brackets after the cursor don't count.
        let closed = "call(foo)";
        assert!(prompt(closed, closed.len() - 1, "rust").is_some());
    }

    #[test]
    fn the_answer_loses_fences_and_what_follows_the_cursor() {
        assert_eq!(clean("```rust\nawn(async move |cx| {\n```", ""), Some("awn(async move |cx| {".into()));
        assert_eq!(clean("foo, bar)", ")"), Some("foo, bar".into()));
        assert_eq!(clean("   \n", ""), None);
        assert_eq!(clean("<CURSOR>x\n\n", ""), Some("x".into()));
        let long = (0..20).map(|n| format!("line{n}")).collect::<Vec<_>>().join("\n");
        assert_eq!(clean(&long, "").unwrap().lines().count(), 8);
    }

    #[test]
    fn the_prompt_holds_the_code_around_the_cursor_only() {
        let text: String = (0..200).map(|n| format!("l{n}\n")).collect();
        let at = text.find("l100\n").unwrap() + 4;
        let asked = prompt(&text, at, "rust").unwrap();
        assert!(asked.contains("l40\n") && !asked.contains("l39\n"), "{asked}");
        assert!(asked.contains("l120") && !asked.contains("l121"), "{asked}");
    }

    /// The editor drops a suggestion's task on the next keystroke: its
    /// request is told to stop.
    #[test]
    fn a_dropped_suggestion_stops_its_request() {
        let abort = dove_llm::AbortSignal::default();
        let stop = StopOnDrop(abort.clone());
        assert!(!abort.is_aborted());
        drop(stop);
        assert!(abort.is_aborted());
    }
}
