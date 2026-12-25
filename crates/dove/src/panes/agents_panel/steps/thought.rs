//! A thought: "Thinking" with a live thoughts box as it streams, then
//! "Thought  The gutter is refreshed from…  4s"; opened, a formatted thoughts
//! box with Copy and "Open thought →" to view the full reasoning in its own
//! pane.

use std::time::Duration;

use dove_agents::{Item, ItemId};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Body, End, Facts, GroupLine, Object, Step, card, group_end, times};
use crate::{
    kit::Control as _,
    panes::agents_panel::{chat::From, task_view::TaskView},
};

pub(super) const ID: &str = "thought";

/// Maximum lines shown inline in the chat's thoughts box before offering
/// "Open full thought →".
const INLINE_MAX_LINES: usize = 12;
/// Maximum bytes shown inline in the chat's thoughts box.
const INLINE_MAX_BYTES: usize = 900;
/// Maximum bytes of live streaming text shown in the inline thoughts box.
const LIVE_MAX_BYTES: usize = 800;
/// Maximum lines of live streaming text shown in the inline thoughts box.
const LIVE_MAX_LINES: usize = 10;

/// The step of thinking item `item` (`text`): thinking still while it is
/// the session's last item and the session works.
pub(super) fn step(item: usize, text: &str, facts: &Facts) -> Step {
    let thinking = facts.working && item + 1 == facts.items.len();
    let first = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    Step {
        item,
        kind: ID,
        icon: IconName::Sparkles,
        verb: if thinking { "Thinking" } else { "Thought" }.into(),
        object: if thinking { Object::Nothing } else { Object::Note(first.to_string().into()) },
        detail: None,
        range: None,
        counts: None,
        badge: None,
        end: if thinking { End::Running } else { End::Took(spent(item, facts)) },
        opens: !thinking,
        shows_body: thinking,
        // Opened, its text is under it: the line is the verb alone.
        opened: Some(Object::Nothing),
        time: None,
        guard_id: None,
    }
}

/// How long thinking item `item` took to stream, to the whole second (under
/// half a second as it was, "0.4s"): to its last words, else the item after
/// it. A transcript read back has one time for a whole answer: `None`.
fn spent(item: usize, facts: &Facts) -> Option<Duration> {
    let Some(Item::Thinking { id, .. }) = facts.items.get(item) else { return None };
    let end = (facts.ended)(id).or_else(|| facts.times.get(item + 1).copied())?;
    let took = end.duration_since(*facts.times.get(item)?).ok()?;
    let secs = (took.as_millis() + 500) / 1000;
    Some(if secs > 0 { Duration::from_secs(secs as u64) } else { took })
}

/// "Thought 6 times".
pub(super) fn group(steps: &[&Step]) -> GroupLine {
    GroupLine {
        icon: IconName::Sparkles,
        verb: "Thought".into(),
        object: Object::Note(times(steps.len()).into()),
        counts: None,
        end: group_end(steps),
    }
}

/// The inline thoughts box: formatted Markdown inside a card with Copy and
/// "Open thought →" (or live streaming tail while the agent is still thinking).
pub(super) fn body(
    item_id: &ItemId,
    text: &str,
    step: &Step,
    body: &Body,
    state: Option<&Entity<TextViewState>>,
    cx: &mut Context<TaskView>,
) -> AnyElement {
    let t = body.t;
    let from = body.at.from;
    let running = step.end == End::Running;

    let copy_text = format_markdown(text);
    let hover = t.surface_hover;

    let (content, note, open_label) = if running {
        let tail = live_tail(text, LIVE_MAX_BYTES, LIVE_MAX_LINES);
        let pulse = crate::motion::duration(Duration::from_millis(1400), cx);
        let live_text = v_flex()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .text_size(px(12.))
            .line_height(px(17.5))
            .text_color(t.text_muted)
            .child(SharedString::from(format!("{tail}▍")));
        let content = if pulse.is_zero() {
            live_text.into_any_element()
        } else {
            live_text
                .with_animation(body.at.id("thinking-live"), Animation::new(pulse).repeat(), |el, delta| {
                    let wave = 0.5 + 0.5 * (delta * std::f32::consts::TAU).cos();
                    el.opacity(0.76 + 0.24 * wave)
                })
                .into_any_element()
        };
        let words = copy_text.split_whitespace().count();
        let note = match words {
            0 => "Thinking…".to_string(),
            1 => "1 word".to_string(),
            n => format!("{n} words"),
        };
        (content, Some(SharedString::from(note)), "Open thought \u{2192}")
    } else {
        let preview = inline_preview(text);
        let rendered = match state {
            Some(state) => {
                let base = Some(
                    body.view
                        .source(from, cx)
                        .map(|source| source.read(cx).cwd().to_path_buf())
                        .unwrap_or_else(|| body.view.shown().read(cx).cwd().to_path_buf()),
                );
                crate::markdown_links::wire(TextView::new(state).selectable(true), base, None).into_any_element()
            }
            None => div().child(SharedString::from(preview.text)).into_any_element(),
        };
        let content = v_flex()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .gap(px(6.))
            .text_size(px(12.))
            .line_height(px(17.5))
            .text_color(t.text_secondary)
            .child(rendered)
            .when(preview.hidden_lines > 0, |this| {
                let suffix = if preview.hidden_lines == 1 { "line" } else { "lines" };
                this.child(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(format!("… {} more {suffix}", preview.hidden_lines))),
                )
            })
            .into_any_element();
        let stats = stats_label(text);
        let note = (!stats.is_empty()).then(|| SharedString::from(stats));
        let open_label = if preview.truncated { "Open full thought \u{2192}" } else { "Open thought \u{2192}" };
        (content, note, open_label)
    };

    let copy_btn = h_flex()
        .id(body.at.id("copy-thought"))
        .control(accesskit::Role::Button, "Copy thought", t)
        .flex_none()
        .gap(px(4.))
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .text_size(px(11.))
        .text_color(t.text_muted)
        .cursor_pointer()
        .hover(move |this| this.bg(hover).text_color(t.text))
        .child(Icon::new(IconName::Copy).size(px(12.)))
        .child("Copy")
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
        })
        .into_any_element();

    let open_id = item_id.clone();
    let open_link = card::link(body.at.id("open-thought"), open_label, t)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            view.open_thought(from, open_id.clone(), window, cx);
        }))
        .into_any_element();

    let box_view = card::shell(t).child(content).child(card::footer(note, vec![copy_btn, open_link], t));

    div().w_full().pl(px(body.indent)).child(box_view).into_any_element()
}

/// Normalize a thought's Markdown without destroying line breaks, lists,
/// headings, or code blocks.
pub(crate) fn format_markdown(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
}

/// Result of bounding a thought for inline chat preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InlinePreview {
    pub text: String,
    pub truncated: bool,
    pub hidden_lines: usize,
}

/// Update active fenced code block state (`Some((marker, run_len))`) for `line`,
/// returning whether `line` itself opened or closed a fence.
fn advance_fence(line: &str, fence: &mut Option<(char, usize)>) -> bool {
    let trimmed = line.trim_start();
    let Some(marker) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') else {
        return false;
    };
    let run = trimmed.bytes().take_while(|&b| b == marker as u8).count();
    if run < 3 {
        return false;
    }
    let rest = &trimmed[run..];
    match *fence {
        None => {
            if marker == '`' && rest.contains('`') {
                return false;
            }
            *fence = Some((marker, run));
            true
        }
        Some((open_marker, open_run)) => {
            if marker == open_marker && run >= open_run && rest.trim().is_empty() {
                *fence = None;
                true
            } else {
                false
            }
        }
    }
}

/// Convert normalized thought text for Markdown display: preserves single line
/// breaks outside fenced code blocks as Markdown hard breaks so line-by-line
/// reasoning steps don't collapse into a single wall of text.
pub(crate) fn markdown_for_display(normalized: &str) -> String {
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out = String::with_capacity(normalized.len() + lines.len() * 2);
    let mut fence = None;
    for (ix, &line) in lines.iter().enumerate() {
        let is_fence = advance_fence(line, &mut fence);
        out.push_str(line);
        if ix + 1 < lines.len() {
            let next = lines[ix + 1];
            let already_breaks = line.ends_with("  ") || line.ends_with('\\');
            let hard_break = fence.is_none() && !is_fence && !already_breaks && !line.trim().is_empty() && !next.trim().is_empty();
            if hard_break {
                out.push_str("  \n");
            } else {
                out.push('\n');
            }
        }
    }
    out
}

/// Bounded inline preview for the chat's thoughts box: preserves Markdown up to
/// [`INLINE_MAX_LINES`] lines and [`INLINE_MAX_BYTES`] bytes, returning the
/// preview text, whether any content was cut, and how many full source lines
/// were omitted.
pub(super) fn inline_preview(text: &str) -> InlinePreview {
    let normalized = format_markdown(text);
    if normalized.is_empty() {
        return InlinePreview { text: String::new(), truncated: false, hidden_lines: 0 };
    }
    let total_lines = normalized.lines().count();
    if total_lines <= INLINE_MAX_LINES && normalized.len() <= INLINE_MAX_BYTES {
        return InlinePreview { text: normalized, truncated: false, hidden_lines: 0 };
    }

    let mut out = String::new();
    let mut kept_lines = 0usize;
    let mut fence = None;

    for line in normalized.lines() {
        if kept_lines >= INLINE_MAX_LINES {
            break;
        }
        let needed = line.len() + usize::from(!out.is_empty());
        if !out.is_empty() && out.len() + needed > INLINE_MAX_BYTES {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        if line.len() > INLINE_MAX_BYTES && out.is_empty() {
            let cut = floor_char_boundary(line, INLINE_MAX_BYTES);
            let slice = &line[..cut];
            let trimmed = slice.rfind(char::is_whitespace).map_or(slice, |at| slice[..at].trim_end());
            out.push_str(if trimmed.is_empty() { slice } else { trimmed });
            out.push('…');
            kept_lines += 1;
            break;
        }
        advance_fence(line, &mut fence);
        out.push_str(line);
        kept_lines += 1;
    }

    if let Some((marker, run)) = fence {
        out.push('\n');
        for _ in 0..run {
            out.push(marker);
        }
    }
    let hidden_lines = total_lines.saturating_sub(kept_lines);
    InlinePreview { text: out.trim_end().to_string(), truncated: true, hidden_lines }
}

/// Make the selectable Markdown state of an opened thought's inline preview.
pub(super) fn text_state(preview: &str, cx: &mut Context<TaskView>) -> Entity<TextViewState> {
    let display = markdown_for_display(preview);
    cx.new(|cx| TextViewState::markdown(&display, cx))
}

/// Compact stats label for a thought footer ("142 words · 12 lines").
pub(crate) fn stats_label(text: &str) -> String {
    let normalized = format_markdown(text);
    if normalized.is_empty() {
        return String::new();
    }
    let words = normalized.split_whitespace().count();
    let lines = normalized.lines().count();
    let word_unit = if words == 1 { "word" } else { "words" };
    if lines > 1 { format!("{words} {word_unit} · {lines} lines") } else { format!("{words} {word_unit}") }
}

/// The tail of a live streaming thought: at most `max_lines` lines and about
/// `max_bytes` bytes, preserving line breaks cleanly.
pub(super) fn live_tail(text: &str, max_bytes: usize, max_lines: usize) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim_end();
    if trimmed.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let start_line = lines.len().saturating_sub(max_lines);
    let tail = lines[start_line..].join("\n");
    if tail.len() <= max_bytes {
        return tail;
    }
    last_words(&tail, max_bytes).to_string()
}

/// About the last `max` bytes of `text`, from a word's start.
pub(super) fn last_words(text: &str, max: usize) -> &str {
    let text = text.trim_end();
    if text.len() <= max {
        return text;
    }
    let mut cut = text.len() - max;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    let rest = &text[cut..];
    rest.find(char::is_whitespace).map_or(rest, |at| rest[at..].trim_start())
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

impl TaskView {
    /// Open thinking item `item` of `from`'s transcript in a dedicated tab in
    /// the centre workspace so it can be read comfortably at full width.
    pub(super) fn open_thought(&mut self, from: From, item: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source(from, cx) else { return };
        let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_thought(source, item, window, cx));
        });
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn format_markdown_preserves_lists_headings_and_code_blocks() {
        let raw = "\r\n  ## Plan\r\n- Check `log.rs`\r\n- Check `thought.rs`\r\n\r\n```rust\r\nlet x = 1;\r\n```\r\n  ";
        let formatted = format_markdown(raw);
        assert_eq!(formatted, "## Plan\n- Check `log.rs`\n- Check `thought.rs`\n\n```rust\nlet x = 1;\n```");
    }

    #[test]
    fn inline_preview_keeps_short_thoughts_intact() {
        let text = "First line.\n\n- Bullet one\n- Bullet two";
        let preview = inline_preview(text);
        assert_eq!(preview.text, text);
        assert!(!preview.truncated);
        assert_eq!(preview.hidden_lines, 0);
    }

    #[test]
    fn inline_preview_truncates_long_thoughts_and_closes_code_fences() {
        let mut lines = vec!["Analyzing:".to_string(), "```rust".to_string()];
        for i in 0..30 {
            lines.push(format!("let line_{i} = {i};"));
        }
        lines.push("```".to_string());
        let text = lines.join("\n");
        let preview = inline_preview(&text);
        assert!(preview.truncated);
        assert!(preview.hidden_lines > 0);
        assert!(preview.text.ends_with("\n```"), "unclosed fence must be closed cleanly: {}", preview.text);

        let tilde = format!("Check:\n~~~text\n{}\n~~~", (0..20).map(|i| format!("row {i}")).collect::<Vec<_>>().join("\n"));
        let tilde_preview = inline_preview(&tilde);
        assert!(tilde_preview.truncated);
        assert!(tilde_preview.text.ends_with("\n~~~"), "tilde fence must be closed cleanly: {}", tilde_preview.text);

        let quad = format!("Nested:\n````md\n```rust\n{}\n```\n````", (0..20).map(|i| format!("x = {i};")).collect::<Vec<_>>().join("\n"));
        let quad_preview = inline_preview(&quad);
        assert!(quad_preview.truncated);
        assert!(quad_preview.text.ends_with("\n````"), "4-backtick fence must close with 4 backticks: {}", quad_preview.text);
    }

    #[test]
    fn inline_preview_handles_single_very_long_utf8_line() {
        let long = "é".repeat(INLINE_MAX_BYTES);
        let preview = inline_preview(&long);
        assert!(preview.text.ends_with('…'));
        assert!(preview.text.len() <= INLINE_MAX_BYTES + '…'.len_utf8());
        assert!(preview.truncated);
        assert_eq!(preview.hidden_lines, 0, "single truncated line has no additional omitted lines");
    }

    #[test]
    fn live_tail_preserves_recent_lines() {
        let text = (1..=20).map(|i| format!("Step {i}")).collect::<Vec<_>>().join("\n");
        let tail = live_tail(&text, 1000, 5);
        assert_eq!(tail, "Step 16\nStep 17\nStep 18\nStep 19\nStep 20");
    }

    #[test]
    fn stats_label_counts_words_and_lines() {
        assert_eq!(stats_label(""), "");
        assert_eq!(stats_label("hello"), "1 word");
        assert_eq!(stats_label("hello world"), "2 words");
        assert_eq!(stats_label("first line\nsecond line here"), "5 words · 2 lines");
    }

    #[test]
    fn markdown_for_display_preserves_single_line_breaks_outside_fences() {
        let input = "b=2: 1+8=9\nb=3: 1+27=28\n\n```rust\nlet a = 1;\nlet b = 2;\n```";
        assert_eq!(markdown_for_display(input), "b=2: 1+8=9  \nb=3: 1+27=28\n\n```rust\nlet a = 1;\nlet b = 2;\n```");

        // Mismatched fence delimiters inside a code block do not end the fence,
        // and inline triple-backtick code spans do not open one.
        let nested = "```md\n~~~\nstill code\n```\n```inline``` text\nnext line";
        assert_eq!(markdown_for_display(nested), "```md\n~~~\nstill code\n```\n```inline``` text  \nnext line");

        // Existing hard breaks are not doubled or broken.
        assert_eq!(markdown_for_display("a\\\nb  \nc"), "a\\\nb  \nc");
    }
}
