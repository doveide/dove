//! Replace with AI ("Find and replace" › Replace with AI): the change
//! described in words ("rename the debounce setting to debounce_ms, but
//! leave local variables and tests alone"); AI goes through what the search
//! found, picks the matches to change and what each becomes, and says why
//! it skipped the rest. Each pick can be turned off; Preview shows them in
//! the Replace preview, Replace N makes them.

use std::{collections::HashMap, path::PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Escape, InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::Deserialize;

use crate::{
    kit::{Btn, Control as _, spinner},
    theme::{Tokens, tokens, with_alpha},
};

/// Lines sent to AI at most.
pub const MAX_CANDIDATES: usize = 200;
/// Who picks: Ask AI's model, else the worker's, as Ctrl+I and Explain.
const ROLE: &str = "ask,worker";

const SYSTEM: &str = "You decide which search matches a code change applies to. You get the change in words and \
numbered lines of code, each holding a match. Answer with only a JSON array, one object per line: \
{\"id\": <number>, \"pick\": true or false, \"with\": \"<the text that replaces the match on that line>\", \
\"why\": \"<a few words: what the line is, or why it is skipped>\"}. No other text.";

/// A line the search found, for AI to pick or skip.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub path: PathBuf,
    /// "settings.rs:44".
    pub place: String,
    pub line: u32,
    /// The line's text, trimmed.
    pub text: String,
    /// The match on it, as found.
    pub found: String,
    pub pick: bool,
    pub with: String,
    pub why: String,
}

/// What AI is asked about `candidates`: those in files that are never sent
/// are left out, so AI doesn't pick them.
pub fn prompt(description: &str, candidates: &[Candidate]) -> String {
    let mut prompt = format!("The change: {description}\n\nLines (id. place: the match | the line):\n");
    for (id, candidate) in candidates.iter().enumerate() {
        if crate::ai::never_send(None, &candidate.path) {
            continue;
        }
        prompt.push_str(&format!("{id}. {}: `{}` | {}\n", candidate.place, candidate.found, candidate.text));
    }
    prompt
}

#[derive(Deserialize)]
struct Answer {
    id: usize,
    #[serde(default)]
    pick: bool,
    #[serde(default)]
    with: String,
    #[serde(default)]
    why: String,
}

/// AI's answer onto `candidates`: each named line picked or skipped with
/// its reason; lines it left out are skipped.
pub fn take_answer(answer: &str, candidates: &mut [Candidate]) -> Result<(), String> {
    let (Some(start), Some(end)) = (answer.find('['), answer.rfind(']')) else {
        return Err("AI's answer had no list in it.".into());
    };
    let answers: Vec<Answer> = serde_json::from_str(&answer[start..=end]).map_err(|err| format!("AI's answer didn't read: {err}"))?;
    for candidate in candidates.iter_mut() {
        candidate.pick = false;
        candidate.why = "Skipped".into();
    }
    for answer in answers {
        let Some(candidate) = candidates.get_mut(answer.id) else {
            continue;
        };
        candidate.pick = answer.pick && !answer.with.is_empty();
        candidate.with = answer.with;
        candidate.why = if candidate.pick || answer.why.starts_with("Skipped") || answer.why.is_empty() {
            answer.why
        } else {
            format!("Skipped: {}", lower_first(&answer.why))
        };
    }
    Ok(())
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// The picks by file and line: what each picked line's matches become.
pub fn picks(candidates: &[Candidate]) -> HashMap<PathBuf, HashMap<u32, String>> {
    let mut picks: HashMap<PathBuf, HashMap<u32, String>> = HashMap::new();
    for candidate in candidates.iter().filter(|candidate| candidate.pick) {
        picks.entry(candidate.path.clone()).or_default().insert(candidate.line, candidate.with.clone());
    }
    picks
}

pub enum AiReplaceEvent {
    Close,
    Preview,
    Replace,
}

enum State {
    Describing,
    Picking { _task: Task<()> },
    Picked,
    Failed(SharedString),
}

/// The Replace with AI card.
pub struct AiReplace {
    input: Entity<TextareaState>,
    pub candidates: Vec<Candidate>,
    /// Matches the search found in all.
    total: usize,
    model: SharedString,
    /// What AI's picking cost ("$0.004", "free").
    cost: Option<String>,
    state: State,
    _input_events: Subscription,
}

impl EventEmitter<AiReplaceEvent> for AiReplace {}

impl AiReplace {
    pub fn new(description: String, candidates: Vec<Candidate>, total: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            // The description wraps, as long as it is (Enter picks).
            let mut input = TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .submit_on_enter(true)
                .placeholder("Describe the change: what to rename, what to leave alone");
            input.set_value(description, window, cx);
            // The suggested description selected: typing replaces it,
            // Enter takes it as it is.
            input.select_all(window, cx);
            input
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let input_events = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.pick(cx);
            }
        });
        Self { input, candidates, total, model: SharedString::default(), cost: None, state: State::Describing, _input_events: input_events }
    }

    pub fn picked(&self) -> usize {
        self.candidates.iter().filter(|candidate| candidate.pick).count()
    }

    /// Send the description and the lines to AI.
    fn pick(&mut self, cx: &mut Context<Self>) {
        let description = self.input.read(cx).value().trim().to_owned();
        if description.is_empty() || self.candidates.is_empty() || matches!(self.state, State::Picking { .. }) {
            return;
        }
        let question = prompt(&description, &self.candidates);
        let (sender, receiver) = smol::channel::unbounded::<String>();
        let asked = cx.background_executor().spawn(async move {
            dove_agents::native::complete_priced(ROLE, SYSTEM, &question, |event| {
                if let dove_agents::native::Streamed::Model(name) = event {
                    let _ = sender.try_send(name.to_owned());
                }
                true
            })
        });
        let task = cx.spawn(async move |this, cx| {
            if let Ok(model) = receiver.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.model = model.into();
                    cx.notify();
                });
            }
            let answer = asked.await;
            let _ = this.update(cx, |this, cx| {
                let taken = answer.map_err(|err| format!("{err:#}")).and_then(|answer| {
                    this.cost = crate::panes::file::cost_text(&answer.provider, answer.cost);
                    take_answer(&answer.text, &mut this.candidates)
                });
                this.state = match taken {
                    Ok(()) => State::Picked,
                    Err(reason) => State::Failed(reason.into()),
                };
                cx.notify();
            });
        });
        self.state = State::Picking { _task: task };
        cx.notify();
    }
}

impl Render for AiReplace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let picked = self.picked();
        let mut rows = v_flex().w_full();
        if matches!(self.state, State::Picked) {
            for (ix, candidate) in self.candidates.iter().enumerate() {
                rows = rows.child(candidate_row(ix, candidate, &t).on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(candidate) = this.candidates.get_mut(ix)
                        && !candidate.with.is_empty()
                    {
                        candidate.pick = !candidate.pick;
                        cx.notify();
                    }
                })));
            }
        }
        let footer = match &self.state {
            State::Describing => h_flex()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(format!("{} matches to go through", self.candidates.len())),
                )
                .child(Btn::new("ai-replace-close", "Close").small().on_click(cx.listener(|_, _, _, cx| cx.emit(AiReplaceEvent::Close))))
                .child(
                    Btn::new("ai-replace-pick", "Pick matches")
                        .small()
                        .primary()
                        .kbd("Enter")
                        .on_click(cx.listener(|this, _, _, cx| this.pick(cx))),
                ),
            State::Picking { .. } => h_flex()
                .gap(px(8.))
                .child(spinner(13., t.purple))
                .child(div().flex_1().text_size(px(11.5)).text_color(t.text_secondary).child("AI is going through the matches"))
                .child(Btn::new("ai-replace-close", "Close").small().on_click(cx.listener(|_, _, _, cx| cx.emit(AiReplaceEvent::Close)))),
            State::Failed(reason) => h_flex()
                .gap(px(8.))
                .child(Icon::new(IconName::CircleAlert).size(px(13.)).text_color(t.red).flex_none())
                .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(reason.clone()))
                .child(Btn::new("ai-replace-close", "Close").small().on_click(cx.listener(|_, _, _, cx| cx.emit(AiReplaceEvent::Close))))
                .child(Btn::new("ai-replace-retry", "Try again").small().primary().on_click(cx.listener(|this, _, _, cx| this.pick(cx)))),
            State::Picked => {
                let model = if self.model.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", crate::panes::file::model_and_cost(&self.model, self.cost.as_deref()))
                };
                h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("{picked} picked of {}{model}", self.total)),
                    )
                    .child(
                        Btn::new("ai-replace-preview", "Preview")
                            .small()
                            .disabled(picked == 0)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AiReplaceEvent::Preview))),
                    )
                    .child(
                        Btn::new("ai-replace-go", format!("Replace {picked}"))
                            .small()
                            .primary()
                            .disabled(picked == 0)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AiReplaceEvent::Replace))),
                    )
            }
        };
        v_flex()
            .id("ai-replace")
            .key_context("DoveAiReplace")
            .w(px(520.))
            // The design's card shows four matches; the rest scroll.
            .max_h(px(320.))
            .rounded(px(12.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(with_alpha(t.purple, 0x59))
            .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
            .font_family(t.ui_font.clone())
            .occlude()
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(AiReplaceEvent::Close)))
            .child(
                v_flex()
                    .flex_none()
                    .gap(px(6.))
                    .pt(px(12.))
                    .px(px(12.))
                    .pb(px(10.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Replace with AI")),
                    )
                    .child(Textarea::new(&self.input).appearance(false).text_size(px(12.5)).line_height(px(18.)).px_0().py_0()),
            )
            .child(div().id("ai-replace-rows").flex_shrink(1.).min_h_0().overflow_y_scroll().child(rows))
            .child(div().flex_none().py(px(10.)).px(px(12.)).child(footer))
    }
}

/// "☑ settings.rs:44  pub debounce: u64,  /  The setting itself".
fn candidate_row(ix: usize, candidate: &Candidate, t: &Tokens) -> Stateful<Div> {
    let on = candidate.pick;
    h_flex()
        .id(("ai-replace-row", ix))
        .control(accesskit::Role::CheckBox, format!("{}: {}, {}", candidate.place, candidate.text, candidate.why), t)
        .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
        .w_full()
        .items_start()
        .gap(px(8.))
        .py(px(6.))
        .px(px(10.))
        .border_b_1()
        .border_color(t.border_subtle)
        .cursor_pointer()
        .hover(|style| style.bg(t.surface_hover))
        .child(checkbox(on, t))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .child(div().flex_none().text_color(t.text_muted).child(candidate.place.clone()))
                        .child(div().min_w_0().truncate().text_color(if on { t.text } else { t.text_muted }).child(candidate.text.clone())),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(if on { t.text_muted } else { t.yellow })
                        .child(candidate.why.clone()),
                ),
        )
}

/// A 14px checkbox: blue with a check when on, outlined when off.
pub fn checkbox(on: bool, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded(px(4.))
        .when(on, |this| this.bg(t.blue).child(Icon::new(IconName::Check).size(px(11.)).text_color(t.text)))
        .when(!on, |this| this.border_1().border_color(t.border_strong))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn candidate(place: &str, line: u32) -> Candidate {
        Candidate {
            path: PathBuf::from(place.split(':').next().unwrap()),
            place: place.into(),
            line,
            text: String::new(),
            found: "debounce".into(),
            pick: false,
            with: String::new(),
            why: String::new(),
        }
    }

    #[test]
    fn ai_picks_lines_and_says_why_it_skipped_the_rest() {
        let mut candidates = vec![candidate("settings.rs:44", 44), candidate("gutter.rs:47", 47), candidate("watch.rs:9", 9)];
        let answer = "Here:\n[{\"id\":0,\"pick\":true,\"with\":\"debounce_ms\",\"why\":\"The setting itself\"},\
                      {\"id\":1,\"pick\":false,\"why\":\"A local variable\"}]";
        take_answer(answer, &mut candidates).unwrap();
        assert!(candidates[0].pick);
        assert_eq!(candidates[0].why, "The setting itself");
        assert_eq!(candidates[1].why, "Skipped: a local variable");
        // Left out of the answer: skipped.
        assert!(!candidates[2].pick);
        let picks = picks(&candidates);
        assert_eq!(picks[&PathBuf::from("settings.rs")][&44], "debounce_ms");
        assert_eq!(picks.len(), 1);
    }

    #[test]
    fn an_answer_without_a_list_fails_plainly() {
        let mut candidates = vec![candidate("a.rs:1", 1)];
        assert!(take_answer("I can't", &mut candidates).is_err());
    }
}
