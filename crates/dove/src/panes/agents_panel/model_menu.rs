//! The chat box's popovers ("Agents panel · interactions" › Model picker,
//! 122167 "The Agents panel's model picker", and "Agents panel · a long
//! task" › the context card): the model picker over the chat box (the
//! shared [`picker`], compact, with its effort row); and what fills the
//! task's context.

use std::sync::Arc;

use dove_agents::{Item, Usage};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use crate::{ai::picker, display_fmt::format_rounded_tokens, theme::Tokens};

/// The model picker as the chat box opens it: over its model pill
/// (`anchor`), its left edge 143px left of the pill's (33355 "Model
/// picker"), with the effort row (`set_effort` gets a new level).
pub(super) fn chat_picker(
    key: String,
    current: Option<Arc<str>>,
    effort: Option<Arc<str>>,
    anchor: Bounds<Pixels>,
    set_effort: impl Fn(Arc<str>, &mut Window, &mut App) + 'static,
) -> picker::Request {
    picker::Request::new(key, current)
        .tools()
        .at(anchor)
        .side(picker::Side::Above)
        .shift(px(-143.))
        .effort(effort.unwrap_or_else(|| "medium".into()), set_effort)
}

/// A model as the picker names it, under its provider's heading: "Opus
/// 5.5", not "Claude Opus 5.5".
pub(crate) fn short_name(name: &str) -> &str {
    name.strip_prefix("Claude ").unwrap_or(name)
}

/// What fills a task's context, as the card lists it: tool output and
/// logs, the conversation, open files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Filling {
    pub tools: u64,
    pub conversation: u64,
    pub files: u64,
}

/// Split the context: the runtime tells files and the rest apart; of the
/// rest, what you and the AI said (estimated from the messages' text, four
/// characters a token) is the conversation, and everything else tool
/// output. The system prompt counts with the conversation.
pub(super) fn filling(usage: &Usage, items: &[Item]) -> Option<Filling> {
    let breakdown = usage.context_breakdown?;
    let said: u64 = items
        .iter()
        .map(|item| match item {
            Item::User { text, .. } | Item::Assistant { text, .. } => text.len() as u64 / 4,
            _ => 0,
        })
        .sum();
    let messages = said.min(breakdown.conversation);
    Some(Filling { tools: breakdown.conversation - messages, conversation: messages + breakdown.system, files: breakdown.files })
}

fn compaction_note(compact_at: Option<f32>, window_size: Option<u64>) -> String {
    match (compact_at, window_size) {
        (Some(at), Some(size)) if at.is_finite() && at > 0.0 && size > 0 => format!(
            "Auto-compacts around {}. Summarizes older turns into handoff notes; the plan, touched files and latest messages stay verbatim.",
            format_rounded_tokens((size as f64 * f64::from(at)).round() as u64)
        ),
        _ => "Summarizes older turns into handoff notes; the plan, touched files and latest messages stay verbatim.".to_owned(),
    }
}

/// The context card, over the ring it opened from.
pub(super) struct ContextCard<'a> {
    usage: Usage,
    items: &'a [Item],
    anchor: Bounds<Pixels>,
}

impl<'a> ContextCard<'a> {
    pub fn new(usage: Usage, items: &'a [Item], anchor: Bounds<Pixels>) -> Self {
        Self { usage, items, anchor }
    }

    pub fn render(self, t: &Tokens, cx: &App, dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> AnyElement {
        let used = self.usage.context_used.unwrap_or(0.);
        let window_size = self.usage.context_window;
        let total = self.usage.context_tokens.or_else(|| Some((window_size? as f32 * used) as u64));
        let headline = match (total, window_size) {
            (Some(total), Some(size)) => format!("{} of {}", format_rounded_tokens(total), format_rounded_tokens(size)),
            _ => format!("{}%", (used * 100.).round() as u32),
        };
        let filling = filling(&self.usage, self.items);
        let parts: Vec<(&str, u64, Hsla)> = match filling {
            Some(filling) => vec![
                ("Tool output and logs", filling.tools, t.pink),
                ("Conversation", filling.conversation, t.blue),
                ("Open files", filling.files, t.green),
            ],
            None => Vec::new(),
        };
        let size = window_size.unwrap_or_else(|| parts.iter().map(|(_, tokens, _)| tokens).sum::<u64>().max(1)) as f32;
        let bar =
            h_flex().w_full().h(px(6.)).rounded(px(3.)).bg(t.surface_active).overflow_hidden().children(
                parts.iter().map(|(_, tokens, color)| div().h_full().w(relative((*tokens as f32 / size).clamp(0., 1.))).bg(*color)),
            );
        let rows = parts.iter().map(|(label, tokens, color)| {
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(div().size(px(7.)).rounded_full().bg(*color))
                .child(div().text_size(px(12.)).text_color(t.text).child(*label))
                .child(div().flex_1())
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(format_rounded_tokens(*tokens)))
        });
        let card = v_flex()
            .id("context-card")
            .w(px(250.))
            .gap(px(9.))
            .py(px(11.))
            .px(px(12.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .shadow(vec![t.drop_shadow(10., 28., 0xa0)])
            .occlude()
            .child(
                h_flex()
                    .w_full()
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Context"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(if used >= crate::ai::context_warning() { t.yellow } else { t.text_secondary })
                            .child(SharedString::from(headline)),
                    ),
            )
            .child(bar)
            .children(rows)
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(16.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(compaction_note(self.usage.compact_at, window_size))),
            )
            .on_mouse_down_out(dismiss);
        deferred(
            anchored()
                .position(point(self.anchor.right() + px(6.), self.anchor.top() - px(8.)))
                .anchor(Anchor::BottomRight)
                .snap_to_window_with_margin(px(8.))
                .child(crate::motion::pop_in("context-card-in", card, 6., cx)),
        )
        .with_priority(2)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use dove_agents::{ContextBreakdown, Item, Usage};

    use super::{Filling, compaction_note, filling};

    #[test]
    fn the_context_splits_into_tools_conversation_and_files() {
        let usage =
            Usage { context_breakdown: Some(ContextBreakdown { system: 4_000, conversation: 158_000, files: 26_000 }), ..Usage::default() };
        let said = Item::Assistant { id: "a".into(), text: "x".repeat(148_000) };
        assert_eq!(filling(&usage, &[said]), Some(Filling { tools: 121_000, conversation: 41_000, files: 26_000 }));
        assert_eq!(filling(&Usage::default(), &[]), None);
    }

    #[test]
    fn compaction_note_reports_effective_threshold_and_ignores_invalid_values() {
        let note = compaction_note(Some(0.224), Some(1_000_000));
        assert!(note.starts_with("Auto-compacts around 224k."), "{note}");
        for (at, size) in [(None, Some(1_000_000)), (Some(0.0), Some(1_000_000)), (Some(f32::NAN), Some(1_000_000)), (Some(0.224), Some(0))]
        {
            let fallback = compaction_note(at, size);
            assert!(!fallback.contains("Auto-compacts around"), "{fallback}");
        }
    }
}
