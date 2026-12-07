//! The chat box's popovers ("Agents panel · interactions" › Model picker,
//! and "Agents panel · a long task" › the context card): the models a task
//! can run on, grouped by provider with what each is good at, and the
//! effort; and what fills the task's context.

use std::sync::Arc;

use dove_agents::{Item, Usage};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::chat::format_tokens;
use crate::{
    tasks::{self, ModelChoice},
    theme::{Tokens, tokens},
};

/// The efforts the picker offers.
const EFFORTS: [&str; 3] = ["low", "medium", "high"];

#[derive(Clone, Debug)]
pub enum ModelMenuEvent {
    /// A model was picked (`provider/id`).
    Picked(Arc<str>),
    /// The effort was set (`None`: thinking off).
    Effort(Option<Arc<str>>),
    Dismissed,
}

pub struct ModelMenu {
    current: Option<Arc<str>>,
    effort: Option<Arc<str>>,
    anchor: Bounds<Pixels>,
    search: Entity<InputState>,
    _subscription: Subscription,
}

impl EventEmitter<ModelMenuEvent> for ModelMenu {}

impl ModelMenu {
    pub fn new(current: Option<Arc<str>>, effort: Option<Arc<str>>, anchor: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a model"));
        search.update(cx, |search, cx| search.focus(window, cx));
        let subscription = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                if let Some(first) = this.shown(cx).first() {
                    cx.emit(ModelMenuEvent::Picked(first.id.clone()));
                }
            }
            _ => {}
        });
        Self { current, effort, anchor, search, _subscription: subscription }
    }

    /// The models the picker lists: each provider's current ones, or those
    /// that match the search.
    fn shown(&self, cx: &App) -> Vec<ModelChoice> {
        tasks::menu_models(&tasks::model_choices(cx), self.current.as_deref(), &self.search.read(cx).value())
    }
}

impl Render for ModelMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let choices = self.shown(cx);
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut group: Option<SharedString> = None;
        for (ix, choice) in choices.into_iter().enumerate() {
            if group.as_ref() != Some(&choice.group) {
                if group.is_some() {
                    rows.push(separator(&t));
                }
                group = Some(choice.group.clone());
                rows.push(
                    div()
                        .w_full()
                        .pt(px(7.))
                        .px(px(9.))
                        .pb(px(3.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .child(SharedString::from(choice.group.to_uppercase()))
                        .into_any_element(),
                );
            }
            let picked = self.current.as_deref() == Some(&*choice.id);
            let logo = crate::chrome::provider_logo::logo(&choice.id, Some(&choice.provider));
            let icon = match logo {
                Some(logo) => Icon::default().path(logo).size(px(12.)).text_color(t.text_secondary).into_any_element(),
                None if choice.group.as_ref() == "On this machine" => Icon::new(IconName::Terminal).size(px(13.)).text_color(t.text_secondary).into_any_element(),
                None => Icon::new(IconName::Globe).size(px(15.)).text_color(t.text_secondary).into_any_element(),
            };
            let id = choice.id.clone();
            let hover = t.veil(0x17);
            rows.push(
                h_flex()
                    .id(("model-row", ix))
                    .w_full()
                    .h(px(26.))
                    .gap(px(9.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .when(picked, |this| this.bg(t.veil(0x17)))
                    .hover(move |this| this.bg(hover))
                    .cursor_pointer()
                    .child(icon)
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(SharedString::from(short_name(&choice.name).to_string())))
                    .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(choice.note.clone()))
                    .child(div().flex_1())
                    .when(picked, |this| this.child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child("✓")))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(ModelMenuEvent::Picked(id.clone()))))
                    .into_any_element(),
            );
        }
        let efforts = EFFORTS.iter().map(|level| {
            let selected = self.effort.as_deref() == Some(*level);
            let label: SharedString = match *level {
                "low" => "Low".into(),
                "medium" => "Medium".into(),
                _ => "High".into(),
            };
            div()
                .id(*level)
                .py(px(2.))
                .px(px(9.))
                .rounded(px(5.))
                .text_size(px(11.5))
                .cursor_pointer()
                .when(selected, |this| this.bg(t.veil(0x1f)).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!selected, |this| this.text_color(t.text_secondary))
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.effort = Some(Arc::from(*level));
                    cx.emit(ModelMenuEvent::Effort(this.effort.clone()));
                    cx.notify();
                }))
        });
        let hover = t.veil(0x17);
        let card = v_flex()
            .id("model-menu")
            .w(px(320.))
            .gap(px(1.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
            .occlude()
            .child(
                h_flex()
                    .w_full()
                    .h(px(28.))
                    .gap(px(7.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                    .child(div().flex_1().child(Input::new(&self.search).appearance(false).text_size(px(12.)))),
            )
            // The rows in a column of their own, so the scrolling box's
            // height limit scrolls them instead of squeezing them.
            .child(div().id("model-menu-rows").w_full().max_h(px(420.)).overflow_y_scroll().child(v_flex().w_full().gap(px(1.)).children(rows)))
            .child(separator(&t))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .pt(px(4.))
                    .px(px(9.))
                    .pb(px(6.))
                    .child(div().text_size(px(12.5)).text_color(t.text).child("Effort"))
                    .child(div().flex_1())
                    .child(h_flex().gap(px(2.)).p(px(2.)).rounded(px(6.)).bg(gpui_kit::black().opacity(0.25)).children(efforts)),
            )
            .child(
                h_flex()
                    .id("model-menu-manage")
                    .w_full()
                    .h(px(26.))
                    .gap(px(9.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .child(Icon::new(IconName::Settings).size(px(19.)).text_color(t.text_secondary))
                    .child(div().text_size(px(12.5)).text_color(t.text).child("Models and providers…"))
                    .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::OpenProvidersSettings), cx);
                        cx.emit(ModelMenuEvent::Dismissed);
                    })),
            )
            .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(ModelMenuEvent::Dismissed)))
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.emit(ModelMenuEvent::Dismissed);
                }
            }));
        // Above the model pill, 7.5px up, its left edge 143px left of the
        // pill's, where the design has it (33355 "Model picker").
        anchored()
            .position(point(self.anchor.left() - px(143.), self.anchor.top() - px(7.5)))
            .anchor(Anchor::BottomLeft)
            .snap_to_window_with_margin(px(8.))
            .child(card)
    }
}

fn separator(t: &Tokens) -> AnyElement {
    div().w_full().py(px(4.)).px(px(6.)).child(div().w_full().h(px(1.)).bg(t.veil(0x14))).into_any_element()
}

/// A model as the picker names it, under its provider's heading: "Opus
/// 5.5", not "Claude Opus 5.5".
pub(super) fn short_name(name: &str) -> &str {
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
                            .text_color(if used >= super::chat::CONTEXT_CARD_FROM { t.yellow } else { t.text_secondary })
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

    use super::{Filling, filling};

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
