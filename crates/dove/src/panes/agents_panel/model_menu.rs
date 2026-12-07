//! The chat box's popovers ("Agents panel · interactions" › Model picker,
//! 122167 "The Agents panel's model picker", and "Agents panel · a long
//! task" › the context card): the model picker over the chat box
//! ([`crate::ai::picker::ModelPicker`] with its effort row); and what fills
//! the task's context.

use std::sync::Arc;

use dove_agents::{Item, Usage};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::chat::format_tokens;
use crate::{
    ai::{
        dialog::{self, Dialog},
        picker::{ModelPicker, ModelPickerEvent},
    },
    tasks::{self, ModelChoice},
    theme::Tokens,
};

#[derive(Clone, Debug)]
pub enum ModelMenuEvent {
    /// A model was picked (`provider/id`).
    Picked(Arc<str>),
    /// The effort was set (`None`: thinking off).
    Effort(Option<Arc<str>>),
    Dismissed,
}

pub struct ModelMenu {
    anchor: Bounds<Pixels>,
    picker: Entity<ModelPicker>,
    _subscription: Subscription,
}

impl EventEmitter<ModelMenuEvent> for ModelMenu {}

impl ModelMenu {
    pub fn new(current: Option<Arc<str>>, effort: Option<Arc<str>>, anchor: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let effort = effort.unwrap_or_else(|| "medium".into());
        let picker = cx.new(|cx| ModelPicker::new(current, Some(effort), window, cx));
        let subscription = cx.subscribe_in(&picker, window, |_, _, event: &ModelPickerEvent, window, cx| match event {
            ModelPickerEvent::Picked(id) => cx.emit(ModelMenuEvent::Picked(id.clone())),
            ModelPickerEvent::Effort(level) => cx.emit(ModelMenuEvent::Effort(Some(level.clone()))),
            ModelPickerEvent::AddProvider => open_providers(Dialog::catalog(), window, cx),
            ModelPickerEvent::Connect(provider) => open_providers(Dialog::connect(provider.clone()), window, cx),
            ModelPickerEvent::Dismissed => cx.emit(ModelMenuEvent::Dismissed),
        });
        Self { anchor, picker, _subscription: subscription }
    }
}

/// Close the menu and open Add a provider on `step` over the window. The
/// dialog opens after the dismissal is handled (the composer takes focus
/// back there), so the dialog's field ends up focused and the composer is
/// where focus returns when it closes.
fn open_providers(step: Dialog, window: &mut Window, cx: &mut Context<ModelMenu>) {
    cx.emit(ModelMenuEvent::Dismissed);
    window.defer(cx, move |window, cx| dialog::open(step, window, cx));
}

impl Render for ModelMenu {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Above the model pill, 7.5px up, its left edge 143px left of the
        // pill's, where the design has it (33355 "Model picker").
        anchored()
            .position(point(self.anchor.left() - px(143.), self.anchor.top() - px(7.5)))
            .anchor(Anchor::BottomLeft)
            .snap_to_window_with_margin(px(8.))
            .child(self.picker.clone())
    }
}

/// A model as the picker names it, under its provider's heading: "Opus
/// 5.5", not "Claude Opus 5.5".
pub(crate) fn short_name(name: &str) -> &str {
    name.strip_prefix("Claude ").unwrap_or(name)
}

/// How many recent models the gear's picker lists.
const QUICK_RECENT: usize = 3;

/// The gear popover's model picker ("Settings · the gear popover" ›
/// Model for new tasks): the starred models, then the recent ones (the one
/// in use first, none twice); a search, or nothing starred or recent, lists
/// the models as the chat's picker does, grouped by provider.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct QuickModels {
    pub starred: Vec<ModelChoice>,
    pub recent: Vec<ModelChoice>,
    pub found: Vec<ModelChoice>,
}

pub(crate) fn quick_models(choices: &[ModelChoice], starred: &[String], recent: &[String], current: Option<&str>, query: &str) -> QuickModels {
    if !query.trim().is_empty() {
        return QuickModels { found: tasks::menu_models(choices, current, query), ..QuickModels::default() };
    }
    let find = |id: &str| choices.iter().find(|choice| &*choice.id == id).cloned();
    let starred_models: Vec<ModelChoice> = starred.iter().filter_map(|id| find(id)).collect();
    let mut ids: Vec<&str> = current.into_iter().collect();
    for id in recent {
        if !ids.contains(&id.as_str()) {
            ids.push(id);
        }
    }
    let recent_models: Vec<ModelChoice> =
        ids.into_iter().filter(|id| !starred.iter().any(|star| star == id)).filter_map(find).take(QUICK_RECENT).collect();
    if starred_models.is_empty() && recent_models.is_empty() {
        return QuickModels { found: tasks::menu_models(choices, current, ""), ..QuickModels::default() };
    }
    QuickModels { starred: starred_models, recent: recent_models, found: Vec::new() }
}

/// What a model costs, as the picker prints it: USD per million input
/// tokens ("$15", "$2.50", "$0.30"), "free" on this machine.
pub(crate) fn price_label(price: Option<f64>) -> String {
    match price {
        Some(price) if price >= 1. && price.fract() < 0.005 => format!("${price:.0}"),
        Some(price) if price > 0. => format!("${price:.2}"),
        _ => "free".to_string(),
    }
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

    pub fn render(self, t: &Tokens, dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> AnyElement {
        let used = self.usage.context_used.unwrap_or(0.);
        let window_size = self.usage.context_window;
        let total = self.usage.context_tokens.or_else(|| Some((window_size? as f32 * used) as u64));
        let headline = match (total, window_size) {
            (Some(total), Some(size)) => format!("{} of {}", format_tokens(total), format_tokens(size)),
            _ => format!("{}%", (used * 100.).round() as u32),
        };
        let filling = filling(&self.usage, self.items);
        let parts: Vec<(&str, u64, Hsla)> = match filling {
            Some(filling) => vec![("Tool output and logs", filling.tools, t.pink), ("Conversation", filling.conversation, t.blue), ("Open files", filling.files, t.green)],
            None => Vec::new(),
        };
        let size = window_size.unwrap_or_else(|| parts.iter().map(|(_, tokens, _)| tokens).sum::<u64>().max(1)) as f32;
        let bar = h_flex()
            .w_full()
            .h(px(6.))
            .rounded(px(3.))
            .bg(t.veil(0x14))
            .overflow_hidden()
            .children(parts.iter().map(|(_, tokens, color)| div().h_full().w(relative((*tokens as f32 / size).clamp(0., 1.))).bg(*color)));
        let rows = parts.iter().map(|(label, tokens, color)| {
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(div().size(px(7.)).rounded_full().bg(*color))
                .child(div().text_size(px(12.)).text_color(t.text).child(*label))
                .child(div().flex_1())
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(format_tokens(*tokens))))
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
            .border_color(t.veil(0x1f))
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
            .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(
                "Compacting summarizes tool output first. Your messages and the plan are kept word for word.",
            ))
            .on_mouse_down_out(dismiss);
        deferred(
            anchored()
                .position(point(self.anchor.right() + px(6.), self.anchor.top() - px(8.)))
                .anchor(Anchor::BottomRight)
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(2)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use dove_agents::{ContextBreakdown, Item, Usage};

    use super::{Filling, filling, price_label, quick_models};
    use crate::tasks::ModelChoice;

    fn choice(id: &str, name: &str) -> ModelChoice {
        ModelChoice {
            id: id.into(),
            name: name.to_string().into(),
            provider: "p".into(),
            note: Default::default(),
            group: "Anthropic".into(),
            price: Some(3.),
            context: 200_000,
            images: false,
        }
    }

    #[test]
    fn the_gear_lists_stars_then_recent_with_the_one_in_use_first() {
        let choices = [choice("a/opus", "Claude Opus 5.5"), choice("a/sonnet", "Claude Sonnet 5"), choice("o/gpt", "GPT-5")];
        let ids = |models: &[ModelChoice]| models.iter().map(|model| model.id.to_string()).collect::<Vec<_>>();
        let starred = ["a/opus".to_string(), "gone/model".to_string()];
        let recent = ["o/gpt".to_string(), "a/opus".to_string()];
        let quick = quick_models(&choices, &starred, &recent, Some("a/sonnet"), "");
        // A starred model that no longer exists is left out; a starred one
        // isn't listed again as recent.
        assert_eq!(ids(&quick.starred), ["a/opus"]);
        assert_eq!(ids(&quick.recent), ["a/sonnet", "o/gpt"]);
        assert!(quick.found.is_empty());
        // A search looks through every model instead.
        let found = quick_models(&choices, &starred, &recent, None, "gpt");
        assert_eq!((found.starred.len(), ids(&found.found)), (0, vec!["o/gpt".to_string()]));
        // Nothing starred or recent: the models, as the chat's picker lists them.
        assert_eq!(quick_models(&choices, &[], &[], None, "").found.len(), 3);
    }

    #[test]
    fn prices_read_as_dollars_per_million_and_local_is_free() {
        assert_eq!(price_label(Some(15.)), "$15");
        assert_eq!(price_label(Some(2.5)), "$2.50");
        assert_eq!(price_label(Some(0.3)), "$0.30");
        assert_eq!(price_label(Some(0.)), "free");
        assert_eq!(price_label(None), "free");
    }

    #[test]
    fn the_context_splits_into_tools_conversation_and_files() {
        let usage = Usage {
            context_breakdown: Some(ContextBreakdown { system: 4_000, conversation: 158_000, files: 26_000 }),
            ..Usage::default()
        };
        let said = Item::Assistant { id: "a".into(), text: "x".repeat(148_000) };
        assert_eq!(filling(&usage, &[said]), Some(Filling { tools: 121_000, conversation: 41_000, files: 26_000 }));
        assert_eq!(filling(&Usage::default(), &[]), None);
    }
}
