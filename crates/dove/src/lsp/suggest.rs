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
/// the one the app's one-shot AI actions use.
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
/// middle of a line, or on a line with nothing typed yet.
pub(super) fn prompt(text: &str, offset: usize, language: &str) -> Option<String> {
    let offset = offset.min(text.len());
    let line_start = text[..offset].rfind('\n').map_or(0, |ix| ix + 1);
    let line_end = text[offset..].find('\n').map_or(text.len(), |ix| offset + ix);
    let typed = &text[line_start..offset];
    let rest = &text[offset..line_end];
    // Only at the end of what is typed: closing brackets and spaces may
    // follow, as auto-closing leaves them.
    if typed.trim().is_empty() || !rest.chars().all(|c| c.is_whitespace() || matches!(c, ')' | ']' | '}' | ';' | '"' | '\'')) {
        return None;
    }
    let before_start = nth_line_start_back(text, line_start, LINES_BEFORE);
    let after_end = nth_line_end_forward(text, line_end, LINES_AFTER);
    Some(format!(
        "Language: {language}\n\n{}{CURSOR}{}",
        &text[before_start..offset],
        &text[offset..after_end]
    ))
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

/// Ask the model for the suggestion at `offset` of `text`. An answer that
/// fails (no model set up, offline) shows nothing.
pub(super) fn suggest(text: &Rope, offset: usize, language: &'static str, cx: &mut App) -> Task<anyhow::Result<lsp::InlineCompletionResponse>> {
    let none = || lsp::InlineCompletionResponse::Array(Vec::new());
    // Settings › Editor › AI suggestions off: none asked for.
    if !crate::settings::store::get::<bool>("editor.ai_suggestions", None) {
        return Task::ready(Ok(none()));
    }
    let source = text.to_string();
    let Some(question) = prompt(&source, offset, language) else {
        return Task::ready(Ok(none()));
    };
    let row = text.offset_to_point(offset.min(text.len())).row;
    let after = text.slice(offset.min(text.len())..text.line_end_offset(row)).to_string();
    cx.background_executor().spawn(async move {
        let answer = match dove_agents::native::complete(ROLE, SYSTEM, &question) {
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

#[cfg(test)]
mod tests {
    use super::{clean, prompt};

    #[test]
    fn asks_only_at_the_end_of_what_is_typed() {
        let text = "fn main() {\n    let task = cx.sp\n}\n";
        let at = text.find("cx.sp").unwrap() + 5;
        let asked = prompt(text, at, "rust").unwrap();
        assert!(asked.contains("let task = cx.sp<CURSOR>\n}"), "{asked}");
        // Mid-word, mid-line, or on a blank line: nothing.
        assert_eq!(prompt(text, at - 2, "rust"), None);
        assert_eq!(prompt("    \n", 4, "rust"), None);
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
}
