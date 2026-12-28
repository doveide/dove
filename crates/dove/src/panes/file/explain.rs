//! Explain, answered right under the code ("Ask AI inside the editor" ›
//! Explain the selection): the selection toolbar's and menus' Explain, and
//! a problem's Explain, ask AI about the lines and its answer streams into
//! a card under them ("✦ Explain  Haiku 5", the answer, "Continue in chat",
//! "Esc closes"). Continue in chat hands the question and the code to the
//! agents panel.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{LineGap, RopeExt as _},
    v_flex,
};
use gpui_kit::*;

use super::{Ask, FilePanel};
use crate::{
    kit::SelectableStyledText,
    theme::{tokens, with_alpha},
};

/// Ask AI's model (First launch's "Who does what › Ask AI"), else the
/// Worker's: the same list as Ctrl+I and Fix with AI.
const ROLE: &str = "ask,worker";
const SYSTEM: &str = "You explain code to the programmer who has it open. Answer in two or three plain sentences: \
what the marked code does and why, no headings, no lists, no code fences.";
/// The card's width, and the characters a line of its answer holds.
const WIDTH: f32 = 540.;
const LINE_CHARS: usize = 80;

/// The answer under the code.
pub(crate) struct Explain {
    /// Under these (0-based) lines.
    lines: Range<usize>,
    question: String,
    model: SharedString,
    /// What the answer cost ("$0.001", "free"), once it is in.
    cost: Option<String>,
    answer: String,
    failed: Option<SharedString>,
    done: bool,
    _task: Task<()>,
}

/// What a one-shot answer cost as it shows beside the model's name:
/// "free" on this computer, "$0.001", "< $0.001"; nothing when the price
/// isn't known.
pub(crate) fn cost_text(provider: &str, cost: Option<f64>) -> Option<String> {
    if crate::ai::is_local_provider(provider) {
        return Some("free".into());
    }
    let cost = cost.filter(|cost| *cost > 0.)?;
    Some(if cost < 0.0005 {
        "< $0.001".into()
    } else if cost < 0.01 {
        format!("${cost:.3}")
    } else {
        crate::display_fmt::format_cost(cost)
    })
}

/// "Haiku 5 · $0.001".
pub(crate) fn model_and_cost(model: &str, cost: Option<&str>) -> String {
    match cost {
        Some(cost) if !model.is_empty() => format!("{model} · {cost}"),
        _ => model.to_owned(),
    }
}

/// The card's height for an answer of `text`: its wrapped lines and the
/// card around them.
pub(crate) fn card_height(text: &str) -> f32 {
    let lines: usize = text.split('\n').map(|line| line.chars().count().div_ceil(LINE_CHARS).max(1)).sum();
    // 8 above, then 10 + header 15 + 8 + lines + 8 + actions 15 + 10, borders.
    8. + 10. + 15. + 8. + lines.max(1) as f32 * 18. + 8. + 15. + 10. + 2.
}

impl FilePanel {
    /// Explain 0-based `lines`: `question` and the lines to AI, its answer
    /// under them.
    pub(super) fn explain_lines(&mut self, lines: Range<usize>, question: String, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered {
            return;
        }
        let text = self.editor.read(cx).text().to_string();
        let place = self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let prompt = super::inline_edit::change_prompt(&text, &lines, &question, &place, crate::panes::language_for(&self.path));
        let (sender, receiver) = smol::channel::unbounded::<(bool, String)>();
        let never_send = crate::ai::never_send(Some(self.deps.project.read(cx).root()), &self.path);
        let work = cx.background_executor().spawn(async move {
            if never_send {
                anyhow::bail!(crate::ai::NEVER_SENT);
            }
            dove_agents::native::complete_priced(ROLE, SYSTEM, &prompt, |event| {
                let _ = match event {
                    dove_agents::native::Streamed::Model(name) => sender.try_send((true, name.to_owned())),
                    dove_agents::native::Streamed::Text(text) => sender.try_send((false, text.to_owned())),
                };
                true
            })
        });
        let task = cx.spawn(async move |this, cx| {
            while let Ok((model, piece)) = receiver.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if let Some(explain) = this.ai.explain.as_mut() {
                        if model {
                            explain.model = piece.into();
                        } else {
                            explain.answer.push_str(&piece);
                        }
                    }
                    this.set_line_gaps(cx);
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let answer = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(explain) = this.ai.explain.as_mut() {
                    explain.done = true;
                    match answer {
                        Ok(answer) => {
                            explain.cost = cost_text(&answer.provider, answer.cost);
                            if explain.answer.trim().is_empty() {
                                explain.answer = answer.text;
                            }
                        }
                        Err(err) => explain.failed = Some(format!("{err:#}").into()),
                    }
                }
                this.set_line_gaps(cx);
                this.reveal_explain(cx);
                cx.notify();
            });
        });
        self.ai.explain = Some(Explain {
            lines,
            question,
            model: SharedString::default(),
            cost: None,
            answer: String::new(),
            failed: None,
            done: false,
            _task: task,
        });
        self.set_line_gaps(cx);
        self.reveal_explain(cx);
        cx.notify();
    }

    /// The card shows whole, under its lines.
    fn reveal_explain(&mut self, cx: &mut Context<Self>) {
        let Some(explain) = &self.ai.explain else {
            return;
        };
        let line_height = f32::from(crate::theme::tokens(cx).editor_line_height);
        let shown = if explain.answer.is_empty() { explain.failed.as_deref().unwrap_or("") } else { &explain.answer };
        let below = explain.lines.len() as f32 * line_height + card_height(shown);
        let first = explain.lines.start;
        self.reveal(first, 0., below, cx);
    }

    /// The selection toolbar's and menus' Explain: the selection, else the
    /// cursor's line.
    pub(super) fn explain_selection(&mut self, question: String, cx: &mut Context<Self>) {
        let lines = {
            let editor = self.editor.read(cx);
            let rope = editor.text();
            let selected = editor.selected_range();
            let first = rope.offset_to_point(selected.start).row;
            let end = rope.offset_to_point(selected.end);
            let last = if end.column == 0 && end.row > first { end.row - 1 } else { end.row };
            first..last + 1
        };
        self.explain_lines(lines, question, cx);
    }

    /// Esc: the card goes. Whether there was one.
    pub(super) fn close_explain(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ai.explain.take().is_none() {
            return false;
        }
        self.set_line_gaps(cx);
        cx.notify();
        true
    }

    /// Continue in chat: the question and the lines to the agents panel.
    fn continue_explain_in_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(explain) = self.ai.explain.take() else {
            return;
        };
        self.set_line_gaps(cx);
        self.send_to_agents(Ask::Question { prompt: explain.question, lines: explain.lines, to: None }, window, cx);
    }

    /// The card's gap under its lines.
    pub(super) fn explain_gap(&self, panel: WeakEntity<FilePanel>) -> Option<LineGap> {
        let explain = self.ai.explain.as_ref()?;
        let shown = explain.failed.as_deref().map_or(explain.answer.as_str(), |failed| failed);
        Some(LineGap::new(explain.lines.end, px(card_height(shown)), move |_, cx| render_card(&panel, cx)))
    }
}

fn render_card(panel: &WeakEntity<FilePanel>, cx: &mut App) -> AnyElement {
    let Some(this) = panel.upgrade() else {
        return div().into_any_element();
    };
    let t = tokens(cx);
    let Some(explain) = this.read(cx).ai.explain.as_ref() else {
        return div().into_any_element();
    };
    let body: SharedString = match (&explain.failed, explain.answer.trim().is_empty(), explain.done) {
        (Some(failed), _, _) => failed.clone(),
        (None, true, false) => "Thinking…".into(),
        (None, true, true) => "AI had nothing to say about it.".into(),
        (None, false, _) => explain.answer.trim().to_owned().into(),
    };
    let failed = explain.failed.is_some();
    let model = model_and_cost(&explain.model, explain.cost.as_deref());
    let (chat, close) = (panel.clone(), panel.clone());
    h_flex()
        .id("explain-card")
        .w_full()
        .pt(px(8.))
        .pl(px(57.))
        .block_mouse_except_scroll()
        .child(
            v_flex()
                .w(px(WIDTH))
                .gap(px(8.))
                .py(px(10.))
                .px(px(12.))
                .rounded(px(10.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(with_alpha(t.purple, 0x59))
                .font_family(t.ui_font.clone())
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Explain"))
                        .child(div().flex_1())
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(model)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(if failed { t.red } else { t.text_secondary })
                        .child(SelectableStyledText::new("explain-card-body", body).focus_handle(this.read(cx).focus_handle.clone())),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(
                            div()
                                .id("explain-chat")
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(t.blue)
                                .child("Continue in chat")
                                .on_click(move |_, window, cx| {
                                    let _ = chat.update(cx, |this, cx| this.continue_explain_in_chat(window, cx));
                                }),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("explain-close")
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(t.text_faint)
                                .child("Esc closes")
                                .on_click(move |_, _, cx| {
                                    let _ = close.update(cx, |this, cx| this.close_explain(cx));
                                }),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{card_height, cost_text, model_and_cost};
    use std::prelude::rust_2024::test;

    #[test]
    fn the_cost_reads_in_tenths_of_a_cent_and_local_is_free() {
        assert_eq!(cost_text("anthropic", Some(0.0012)).as_deref(), Some("$0.001"));
        assert_eq!(cost_text("anthropic", Some(0.0001)).as_deref(), Some("< $0.001"));
        assert_eq!(cost_text("anthropic", Some(0.412)).as_deref(), Some("$0.41"));
        assert_eq!(cost_text("anthropic", None), None);
        assert_eq!(cost_text("ollama", None).as_deref(), Some("free"));
        assert_eq!(model_and_cost("Haiku 5", Some("$0.001")), "Haiku 5 · $0.001");
        assert_eq!(model_and_cost("", Some("$0.001")), "");
    }

    #[test]
    fn the_card_grows_with_the_answer() {
        let one = card_height("Short.");
        assert_eq!(card_height(""), one);
        // A paragraph of 170 characters wraps to three lines.
        assert_eq!(card_height(&"x".repeat(170)), one + 2. * 18.);
        assert_eq!(card_height("a\nb"), one + 18.);
    }
}
