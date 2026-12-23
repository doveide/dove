//! Ctrl+I, "change these lines" ("Dove IDE · Ctrl+I: change these lines"):
//! a prompt card under the selected lines ("✦ Change lines 46–48"), the
//! lines tinted blue; on an empty line it writes new code there ("✦ Write
//! code at line 120"). Change (Enter) sends the lines, the code around them
//! and the words to the model, whose answer streams into the lines as a
//! change to keep or undo (`ai_change`). Ask instead hands the lines and the
//! words to the agents. On lines an agent is changing the card says so and
//! offers to wait for it or take over.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Escape, Input, InputEvent, InputState, LineBackground, OverviewRulerDecoration, OverviewRulerLane, RopeExt as _},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Ask, FilePanel};
use crate::{
    chrome::{
        floating::{self, Afloat},
        provider_logo,
    },
    kit::{Menu, MenuEvent, MenuItem, Role},
    theme::{Tokens, tokens, with_alpha},
};

const WIDTH: f32 = 600.;
/// The roles whose model makes the change until another is picked: Ask
/// AI's own (First launch's "Who does what"), else the Worker's.
const DEFAULT_ROLE: &str = "ask,worker";
/// Lines of code around the asked lines the model sees.
const CONTEXT_LINES: usize = 80;
const START: &str = "<<<CHANGE>>>";
const END: &str = "<<<END>>>";

pub(super) const SYSTEM: &str = "You edit code. You get part of a file with the lines to change between <<<CHANGE>>> and \
<<<END>>>, and what to do. Answer with only the new text of those lines, as it must stand in the file (the same \
indentation), with no explanation and no code fences. Change nothing outside them. When the marked line is empty, \
write the new code that belongs there.";

/// What the model is asked: the instruction, then the code around 0-based
/// `lines` of `text` with those lines marked.
pub(crate) fn change_prompt(text: &str, lines: &Range<usize>, instruction: &str, place: &str, language: &str) -> String {
    let all: Vec<&str> = text.split('\n').collect();
    let first = lines.start.min(all.len());
    let end = lines.end.max(first).min(all.len());
    let from = first.saturating_sub(CONTEXT_LINES);
    let to = (end + CONTEXT_LINES).min(all.len());
    let mut prompt = format!("File: {place} ({language})\nWhat to do: {instruction}\n\n");
    for line in &all[from..first] {
        prompt.push_str(line);
        prompt.push('\n');
    }
    prompt.push_str(START);
    prompt.push('\n');
    for line in &all[first..end] {
        prompt.push_str(line);
        prompt.push('\n');
    }
    prompt.push_str(END);
    prompt.push('\n');
    for line in &all[end..to] {
        prompt.push_str(line);
        prompt.push('\n');
    }
    prompt
}

/// The model's answer as the lines' new text: fences and stray markers
/// taken off, no newline at the end. An answer that came trimmed loses the
/// first line's indent: an unindented first line gets `indent`, the first
/// changed line's.
pub(crate) fn new_lines(answer: &str, indent: &str) -> String {
    let mut lines: Vec<&str> = answer.trim_end().split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    if lines.first().is_some_and(|line| line.trim_start().starts_with("```")) {
        lines.remove(0);
        if let Some(end) = lines.iter().rposition(|line| line.trim_start().starts_with("```")) {
            lines.truncate(end);
        }
    }
    lines.retain(|line| !matches!(line.trim(), START | END));
    // Blank lines the model put around its answer.
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let trimmed = lines.first().is_some_and(|line| !line.starts_with(char::is_whitespace));
    let text = lines.join("\n");
    if trimmed && !text.is_empty() { format!("{indent}{text}") } else { text }
}

/// "lines 46–48", "line 46".
fn lines_label(lines: &Range<usize>) -> String {
    let (first, last) = (lines.start + 1, lines.end.max(lines.start + 1));
    if first == last { format!("line {first}") } else { format!("lines {first}–{last}") }
}

/// A role and the model it runs on, for the model chip.
#[derive(Clone)]
struct Choice {
    role: &'static str,
    model: SharedString,
    logo: Option<&'static str>,
}

pub(crate) enum PromptEvent {
    Dismissed {
        refocus: bool,
    },
    /// Change: the words, and the roles whose model makes the change.
    Change {
        instruction: String,
        role: &'static str,
    },
    /// Wait for the agent changing the lines, then change them.
    Wait {
        instruction: String,
        role: &'static str,
    },
    AskInstead(String),
}

/// The prompt card.
pub(crate) struct InlinePrompt {
    input: Entity<InputState>,
    lines: Range<usize>,
    /// New code on an empty line.
    write: bool,
    /// The agent changing these lines right now.
    agent: Option<Role>,
    /// "gutter.rs 46–48".
    place: SharedString,
    choices: Vec<Choice>,
    picked: usize,
    picker: Option<(Entity<Menu>, Subscription)>,
    anchor: Point<Pixels>,
    closed: bool,
    afloat: Afloat,
    _input_events: Subscription,
    _load: Task<()>,
}

impl EventEmitter<PromptEvent> for InlinePrompt {}

impl InlinePrompt {
    fn new(
        lines: Range<usize>,
        write: bool,
        agent: Option<Role>,
        name: &str,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = if write { "Describe the code to write" } else { "Describe the change" };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let input_events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.change(window, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        // The roles and their models, read off the UI thread.
        let load = cx.spawn(async move |this, cx| {
            let (roles, ask) = cx
                .background_executor()
                .spawn(async {
                    // Ask AI's own model (`roles.ask`, First launch's "Who
                    // does what › Ask AI"): not one of the runtime's roles.
                    let ask = (|| {
                        let (dir, catalog, auth) =
                            (dove_agents::native::agent_dir()?, dove_agents::native::catalog().ok()?, dove_agents::native::auth().ok()?);
                        dove_agent::assigned_model(&catalog, &*auth, &dir, "ask")
                    })();
                    (dove_agents::native::roles(), ask)
                })
                .await;
            let Ok(roles) = roles else {
                return;
            };
            let mut choices: Vec<Choice> = Vec::new();
            // Ask AI's choice asks with the whole list, as Fix with AI does.
            let ask = ask.map(|model| (DEFAULT_ROLE, model));
            for (role, model) in ask.into_iter().chain(roles.into_iter().filter_map(|info| Some((info.role, info.model?)))) {
                if choices.iter().any(|choice| *choice.model == *model.name) {
                    continue;
                }
                choices.push(Choice {
                    role,
                    model: model.name.to_string().into(),
                    logo: provider_logo::logo(&model.id, Some(&model.provider)),
                });
            }
            let _ = this.update(cx, |this, cx| {
                // Ask AI's model, else the Worker's.
                this.picked = [DEFAULT_ROLE, "worker"]
                    .into_iter()
                    .find_map(|role| choices.iter().position(|choice| choice.role == role))
                    .unwrap_or(0);
                this.choices = choices;
                cx.notify();
            });
        });
        let place = format!("{name} {}", lines_label(&lines).trim_start_matches("lines ").trim_start_matches("line ")).into();
        Self {
            input,
            lines,
            write,
            agent,
            place,
            choices: Vec::new(),
            picked: 0,
            picker: None,
            anchor,
            closed: false,
            // A popover under the code, as rename's.
            afloat: floating::enter(floating::Kind::Rename, window, cx),
            _input_events: input_events,
            _load: load,
        }
    }

    fn dismiss(&mut self, refocus: bool, cx: &mut Context<Self>) {
        if !self.closed {
            self.closed = true;
            cx.emit(PromptEvent::Dismissed { refocus });
        }
    }

    fn instruction(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    /// The picked model's role; until the models are read, Ask AI's.
    fn role(&self) -> &'static str {
        self.choices.get(self.picked).map_or(DEFAULT_ROLE, |choice| choice.role)
    }

    fn change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let instruction = self.instruction(cx);
        if instruction.is_empty() {
            return;
        }
        cx.emit(PromptEvent::Change { instruction, role: self.role() });
    }

    fn wait(&mut self, cx: &mut Context<Self>) {
        let instruction = self.instruction(cx);
        if !instruction.is_empty() {
            cx.emit(PromptEvent::Wait { instruction, role: self.role() });
        }
    }

    fn ask_instead(&mut self, cx: &mut Context<Self>) {
        let instruction = self.instruction(cx);
        if !instruction.is_empty() {
            cx.emit(PromptEvent::AskInstead(instruction));
        }
    }

    fn open_picker(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let items = self
            .choices
            .iter()
            .enumerate()
            .map(|(ix, choice)| {
                let this = this.clone();
                let role = match choice.role {
                    "lead" => "Lead".to_string(),
                    "ask" | DEFAULT_ROLE => "Ask AI".to_string(),
                    role => {
                        let mut chars = role.chars();
                        chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
                    }
                };
                MenuItem::new(choice.model.clone()).detail(role).checked(ix == self.picked).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.picked = ix;
                        cx.notify();
                    });
                })
            })
            .collect();
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopLeft, window, cx).width(220.));
        let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, window, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.picker = None;
                this.input.update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }
        });
        self.picker = Some((menu, subscription));
        cx.notify();
    }
}

impl Render for InlinePrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let title =
            if self.write { format!("Write code at {}", lines_label(&self.lines)) } else { format!("Change {}", lines_label(&self.lines)) };
        let (status, status_color): (SharedString, Hsla) = match self.agent {
            Some(role) => (format!("{} is changing these lines", role.label()).into(), role.color(&t)),
            None => ("Esc to close".into(), t.text_muted),
        };
        let choice = self.choices.get(self.picked).cloned();
        let model = choice.map(|choice| {
            h_flex()
                .id("inline-model")
                .flex_none()
                .gap(px(5.))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|style| style.bg(t.surface_hover))
                .text_size(px(12.))
                .text_color(t.text_secondary)
                .children(choice.logo.map(|logo| svg().path(logo).flex_none().size(px(12.)).text_color(t.text_secondary)))
                .child(choice.model)
                .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
                .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                    this.open_picker(event.position(), window, cx);
                }))
        });
        let this_change = cx.weak_entity();
        let ask = this_change.clone();
        let wait = this_change.clone();
        v_flex()
            .id("inline-prompt")
            .key_context("DoveInlinePrompt")
            .w(px(WIDTH))
            .pt(px(9.))
            .pb(px(9.))
            .pl(px(12.))
            .pr(px(10.))
            .gap(px(8.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(with_alpha(t.purple, 0x8c))
            .shadow(vec![Tokens::drop_shadow(&t, 12., 32., 0xb0)])
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.dismiss(true, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .w_full()
                    .h(px(15.))
                    .gap(px(8.))
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.purple).child(title))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(status_color).child(status)),
            )
            // 15092's line: 13px words on a 16px row, flush with the title;
            // the row holds the input to 16px whatever its own line height.
            .child(
                h_flex()
                    .w_full()
                    .h(px(16.))
                    .overflow_hidden()
                    .child(Input::new(&self.input).appearance(false).text_size(px(13.)).px_0().py_0().h(px(16.))),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(5.))
                            .pt(px(2.))
                            .pb(px(2.))
                            .pl(px(5.))
                            .pr(px(7.))
                            .rounded(px(5.))
                            .bg(with_alpha(t.blue, 0x24))
                            .text_size(px(11.5))
                            .text_color(t.blue)
                            .child(Icon::new(IconName::FileText).size(px(13.)).text_color(t.blue))
                            .child(self.place.clone()),
                    )
                    .children(model)
                    .child(div().flex_1())
                    // 15092's buttons: Ask instead 23px outlined, Change 21px
                    // filled, both padded 3/9 on 15px text.
                    .child(super::disk::outline_button("inline-ask", "Ask instead", &t).pl(px(9.)).on_click(move |_, _, cx| {
                        let _ = ask.update(cx, |this, cx| this.ask_instead(cx));
                    }))
                    .when(self.agent.is_some(), |this| {
                        this.child(super::disk::outline_button("inline-wait", "Wait", &t).pl(px(9.)).on_click(move |_, _, cx| {
                            let _ = wait.update(cx, |this, cx| this.wait(cx));
                        }))
                    })
                    .child(
                        h_flex()
                            .id("inline-change")
                            .flex_none()
                            .gap(px(6.))
                            .py(px(3.))
                            .px(px(9.))
                            .rounded(px(6.))
                            .bg(t.primary)
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.on_primary)
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .hover(|style| style.opacity(0.88))
                            .child(match (self.agent.is_some(), self.write) {
                                (true, _) => "Take over",
                                (false, true) => "Write",
                                (false, false) => "Change",
                            })
                            .child(
                                div()
                                    .font_family(t.mono_font.clone())
                                    .font_weight(FontWeight::NORMAL)
                                    .text_size(px(10.))
                                    .text_color(t.text_faint)
                                    .child("Enter"),
                            )
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                let _ = this_change.update(cx, |this, cx| this.change(window, cx));
                            }),
                    ),
            )
            .children(self.picker.as_ref().map(|(menu, _)| crate::kit::menu_overlay(menu, cx)))
    }
}

/// Lines Ctrl+I was asked to change once the agent on them is done.
pub(crate) struct Waiting {
    lines: Range<usize>,
    instruction: String,
    role: &'static str,
}

impl FilePanel {
    /// Ctrl+I: the prompt under the selected lines (the cursor's line
    /// without a selection).
    pub(super) fn open_inline_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.view_only {
            return;
        }
        let (lines, anchor, write) = {
            let editor = self.editor.read(cx);
            let rope = editor.text();
            let selected = editor.selected_range();
            let first = rope.offset_to_point(selected.start).row;
            let end = rope.offset_to_point(selected.end);
            // A selection of whole lines ends at the start of the next.
            let last = if end.column == 0 && end.row > first { end.row - 1 } else { end.row };
            let start = rope.line_start_offset(first);
            let last_end = rope.line_end_offset(last);
            let write = first == last && rope.slice(start..last_end).to_string().trim().is_empty();
            let left = editor.range_to_bounds(&(start..start));
            let bottom = editor.range_to_bounds(&(last_end..last_end));
            let anchor = match (left, bottom) {
                (Some(left), Some(bottom)) => point(left.left() + px(30.), bottom.bottom() + px(4.)),
                _ => editor.input_bounds().origin,
            };
            (first..last + 1, anchor, write)
        };
        let agent = self.agent_on(&lines, cx);
        let name = self.name.to_string();
        let prompt = cx.new(|cx| InlinePrompt::new(lines.clone(), write, agent, &name, anchor, window, cx));
        let subscription = cx.subscribe_in(&prompt, window, |this, prompt, event: &PromptEvent, window, cx| {
            let lines = prompt.read(cx).lines.clone();
            match event {
                PromptEvent::Dismissed { refocus } => this.close_inline_prompt(*refocus, window, cx),
                PromptEvent::Change { instruction, role } => {
                    this.close_inline_prompt(true, window, cx);
                    this.start_ai_change(lines, instruction.clone(), role, window, cx);
                }
                PromptEvent::Wait { instruction, role } => {
                    this.close_inline_prompt(true, window, cx);
                    let agent = this.agent_on(&lines, cx).map_or("The agent", |role| role.label());
                    this.ai.waiting = Some(Waiting { lines: lines.clone(), instruction: instruction.clone(), role });
                    this.tint_asked(&lines, cx);
                    crate::workspace::notify(
                        window,
                        cx,
                        crate::project::NoticeLevel::Info,
                        format!("Ask AI changes {} once {agent} is done with them.", lines_label(&lines)),
                    );
                }
                PromptEvent::AskInstead(instruction) => {
                    this.send_to_agents(Ask::Question { prompt: instruction.clone(), lines, to: None }, window, cx);
                    this.close_inline_prompt(false, window, cx);
                }
            }
        });
        self.ai.prompt = Some((prompt, subscription));
        self.tint_asked(&lines, cx);
        cx.notify();
    }

    /// The agent changing any of 0-based `lines` right now.
    fn agent_on(&self, lines: &Range<usize>, cx: &App) -> Option<Role> {
        lines.clone().find_map(|row| super::agent_changes::agent_editing_line(&self.path, row, cx))
    }

    /// The asked lines, tinted, and their mark on the scrollbar.
    fn tint_asked(&mut self, lines: &Range<usize>, cx: &mut Context<Self>) {
        if self.ai.has_change() {
            return;
        }
        let t = tokens(cx);
        let range = self.rows_range(lines, cx);
        self.ai.backgrounds.set(vec![LineBackground::new(range.clone(), with_alpha(t.blue, 0x29))], cx);
        self.ai.ruler.set(vec![OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Full).with_color(t.blue)], cx);
    }

    /// The agent left the lines Ctrl+I waits for: change them now.
    pub(super) fn run_waiting_ai_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(waiting) = &self.ai.waiting else {
            return;
        };
        if self.agent_on(&waiting.lines, cx).is_some() {
            return;
        }
        let Some(waiting) = self.ai.waiting.take() else {
            return;
        };
        self.start_ai_change(waiting.lines, waiting.instruction, waiting.role, window, cx);
    }

    /// Byte range of 0-based `lines` in the buffer.
    pub(super) fn rows_range(&self, lines: &Range<usize>, cx: &App) -> Range<usize> {
        let rope = self.editor.read(cx).text();
        let count = rope.lines_len().max(1);
        let first = lines.start.min(count - 1);
        let last = lines.end.saturating_sub(1).max(lines.start).min(count - 1);
        let start = rope.line_start_offset(first);
        let end = rope.line_end_offset(last).max((start + 1).min(rope.len()));
        start..end
    }

    fn close_inline_prompt(&mut self, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ai.prompt = None;
        if !self.ai.has_change() && self.ai.waiting.is_none() {
            self.ai.backgrounds.set(Vec::new(), cx);
            self.ai.ruler.set(Vec::new(), cx);
        }
        if refocus {
            self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
    }

    /// Fix with AI (the quick-fix menu and the problem's hover card):
    /// 0-based `lines` changed by Ask AI's model as `instruction` says,
    /// streaming in place as a change to keep or undo.
    pub(super) fn fix_with_ai(&mut self, lines: Range<usize>, instruction: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.view_only {
            return;
        }
        self.start_ai_change(lines, instruction, DEFAULT_ROLE, window, cx);
    }

    /// The prompt card, floating under its lines.
    pub(super) fn render_inline_prompt(&self) -> Option<AnyElement> {
        let (prompt, _) = self.ai.prompt.as_ref()?;
        Some(PromptLayer { prompt: prompt.clone() }.into_any_element())
    }
}

/// The prompt card in a layer over the pane, where it was anchored.
#[derive(IntoElement)]
struct PromptLayer {
    prompt: Entity<InlinePrompt>,
}

impl RenderOnce for PromptLayer {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let prompt = self.prompt.read(cx);
        floating::layer(&prompt.afloat, prompt.anchor, self.prompt.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{change_prompt, lines_label, new_lines};
    use std::prelude::rust_2024::test;

    #[test]
    fn the_prompt_marks_the_asked_lines() {
        let text = "a\nb\nc\nd\n";
        let prompt = change_prompt(text, &(1..3), "upper case", "x.rs", "rust");
        assert!(prompt.contains("What to do: upper case"), "{prompt}");
        assert!(prompt.contains("a\n<<<CHANGE>>>\nb\nc\n<<<END>>>\nd\n"), "{prompt}");
    }

    #[test]
    fn the_answer_loses_fences_markers_and_blank_edges() {
        assert_eq!(new_lines("```rust\n    let x = 1;\n```\n", "  "), "    let x = 1;");
        assert_eq!(new_lines("<<<CHANGE>>>\n\n  a\n  b\n<<<END>>>", "    "), "  a\n  b");
        assert_eq!(new_lines("x", ""), "x");
        // The trimmed answer's first line gets the changed line's indent back.
        assert_eq!(new_lines("loop {\n        a;\n    }", "    "), "    loop {\n        a;\n    }");
        // A streamed answer keeps its own indent.
        assert_eq!(new_lines("    loop {\n        a;\n    }\n", "    "), "    loop {\n        a;\n    }");
    }

    #[test]
    fn lines_read_as_the_card_says_them() {
        assert_eq!(lines_label(&(45..48)), "lines 46–48");
        assert_eq!(lines_label(&(45..46)), "line 46");
    }
}
