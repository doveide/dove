//! Ctrl+I, "change these lines" ("Dove IDE · Ctrl+I: change these lines"):
//! a prompt card under the selected lines ("✦ Change lines 46–48"), the
//! lines tinted blue. Change (Enter) sends the lines, the code around them
//! and the words to the model; its answer replaces the lines in place and
//! shows like an agent's change, AI's: the old lines struck through above,
//! the new ones on green with AI's purple bar, Undo and Keep (Ctrl Y). Ask
//! instead hands the lines and the words to the agents.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::component::{
    Icon, h_flex,
    input::{
        Escape, GutterDecoration, GutterDecorationCollection, Input, InputEvent, InputState, LineBackground,
        LineBackgroundCollection, LineGap, OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane,
        RopeExt as _,
    },
    v_flex,
};
use gpui_kit::*;

use super::{
    Ask, FilePanel,
    agent_changes::{BAR_HEIGHT, removed_line},
};
use crate::{
    chrome::{
        floating::{self, Afloat},
        provider_logo,
    },
    kit::{Btn, Menu, MenuEvent, MenuItem, Role, role_icon},
    theme::{Tokens, tokens, with_alpha},
};

const WIDTH: f32 = 600.;
/// The role whose model makes the change until another is picked.
const DEFAULT_ROLE: &str = "worker";
/// Lines of code around the asked lines the model sees.
const CONTEXT_LINES: usize = 80;
const START: &str = "<<<CHANGE>>>";
const END: &str = "<<<END>>>";

const SYSTEM: &str = "You edit code. You get part of a file with the lines to change between <<<CHANGE>>> and \
<<<END>>>, and what to do. Answer with only the new text of those lines, as it must stand in the file (the same \
indentation), with no explanation and no code fences. Change nothing outside them.";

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
/// taken off, no newline at the end. The answer comes trimmed
/// (`native::complete`), which takes the first line's indent with it: an
/// unindented first line gets `indent`, the first changed line's.
pub(crate) fn new_lines(answer: &str, indent: &str) -> String {
    let mut lines: Vec<&str> = answer.trim_end().split('\n').collect();
    let trimmed = lines.first().is_some_and(|line| !line.starts_with(char::is_whitespace) && !matches!(line.trim(), START | END) && !line.starts_with("```"));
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
    let text = lines.join("\n");
    if trimmed && !text.is_empty() && !text.starts_with(char::is_whitespace) { format!("{indent}{text}") } else { text }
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
    Dismissed { refocus: bool },
    /// Change: the words, and the role whose model makes the change.
    Change { instruction: String, role: &'static str },
    AskInstead(String),
}

/// The prompt card.
pub(crate) struct InlinePrompt {
    input: Entity<InputState>,
    lines: Range<usize>,
    /// "gutter.rs 46–48".
    place: SharedString,
    choices: Vec<Choice>,
    picked: usize,
    picker: Option<(Entity<Menu>, Subscription)>,
    /// The model is working on the change.
    busy: bool,
    error: Option<SharedString>,
    anchor: Point<Pixels>,
    closed: bool,
    afloat: Afloat,
    _input_events: Subscription,
    _load: Task<()>,
}

impl EventEmitter<PromptEvent> for InlinePrompt {}

impl InlinePrompt {
    fn new(lines: Range<usize>, name: &str, anchor: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Describe the change"));
        let input_events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.change(window, cx),
            InputEvent::Change if this.error.take().is_some() => cx.notify(),
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        // The roles and their models, read off the UI thread.
        let load = cx.spawn(async move |this, cx| {
            let roles = cx.background_executor().spawn(async { dove_agents::native::roles() }).await;
            let Ok(roles) = roles else {
                return;
            };
            let mut choices: Vec<Choice> = Vec::new();
            for info in roles {
                let Some(model) = info.model else {
                    continue;
                };
                if choices.iter().any(|choice| *choice.model == *model.name) {
                    continue;
                }
                choices.push(Choice {
                    role: info.role,
                    model: model.name.to_string().into(),
                    logo: provider_logo::logo(&model.id, Some(&model.provider)),
                });
            }
            let _ = this.update(cx, |this, cx| {
                this.picked = choices.iter().position(|choice| choice.role == DEFAULT_ROLE).unwrap_or(0);
                this.choices = choices;
                cx.notify();
            });
        });
        let place = format!("{name} {}", lines_label(&lines).trim_start_matches("lines ").trim_start_matches("line ")).into();
        Self {
            input,
            lines,
            place,
            choices: Vec::new(),
            picked: 0,
            picker: None,
            busy: false,
            error: None,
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

    fn change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let instruction = self.instruction(cx);
        if self.busy || instruction.is_empty() {
            return;
        }
        let role = self.choices.get(self.picked).map_or(DEFAULT_ROLE, |choice| choice.role);
        self.busy = true;
        self.error = None;
        cx.emit(PromptEvent::Change { instruction, role });
        cx.notify();
    }

    fn ask_instead(&mut self, cx: &mut Context<Self>) {
        let instruction = self.instruction(cx);
        if !instruction.is_empty() {
            cx.emit(PromptEvent::AskInstead(instruction));
        }
    }

    /// The model failed: say why, and let the words be sent again.
    pub(crate) fn failed(&mut self, error: SharedString, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = Some(error);
        cx.notify();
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
        let title = format!("Change {}", lines_label(&self.lines));
        let status: SharedString = match (&self.error, self.busy) {
            (Some(error), _) => error.clone(),
            (None, true) => "Changing…".into(),
            (None, false) => "Esc to close".into(),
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
                .hover(|style| style.bg(t.veil(0x0d)))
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
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(if self.error.is_some() { t.red } else { t.text_muted })
                            .child(status),
                    ),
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
                            .child("Change")
                            .child(div().font_family(t.mono_font.clone()).font_weight(FontWeight::NORMAL).text_size(px(10.)).text_color(t.text_faint).child("Enter"))
                            .when(self.busy, |this| this.opacity(0.4))
                            .when(!self.busy, |this| {
                                this.cursor_pointer().hover(|style| style.opacity(0.88)).on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    let _ = this_change.update(cx, |this, cx| this.change(window, cx));
                                })
                            }),
                    ),
            )
            .children(self.picker.as_ref().map(|(menu, _)| crate::kit::menu_overlay(menu, cx)))
    }
}

/// Ctrl+I's change in the buffer, waiting for Keep or Undo.
pub(crate) struct AiChange {
    /// Its lines in the buffer, 0-based.
    pub lines: Range<usize>,
    /// The lines it replaced.
    pub removed: Vec<String>,
    /// Its text, to notice when the lines were edited since.
    pub text: String,
}

/// A file pane's Ctrl+I: the open prompt, the change waiting for Keep or
/// Undo, and their marks in the editor.
pub(crate) struct AiEdits {
    prompt: Option<(Entity<InlinePrompt>, Subscription)>,
    change: Option<AiChange>,
    working: Task<()>,
    backgrounds: LineBackgroundCollection,
    gutter: GutterDecorationCollection,
    ruler: OverviewRulerDecorationCollection,
}

impl AiEdits {
    pub fn new(editor: &Entity<gpui_kit::component::input::EditorState>, cx: &mut App) -> Self {
        let (backgrounds, gutter, ruler) = editor.update(cx, |editor, cx| {
            (
                editor.create_line_backgrounds_collection(Vec::new(), cx),
                editor.create_gutter_decorations_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            )
        });
        Self { prompt: None, change: None, working: Task::ready(()), backgrounds, gutter, ruler }
    }

    /// Whether the change covers 0-based `line`.
    pub fn covers(&self, line: usize) -> bool {
        self.change.as_ref().is_some_and(|change| change.lines.contains(&line) || (change.lines.is_empty() && change.lines.start == line))
    }
}

impl FilePanel {
    /// Ctrl+I: the prompt under the selected lines (the cursor's line
    /// without a selection).
    pub(super) fn open_inline_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered {
            return;
        }
        let (lines, anchor) = {
            let editor = self.editor.read(cx);
            let rope = editor.text();
            let selected = editor.selected_range();
            let first = rope.offset_to_point(selected.start).row;
            let end = rope.offset_to_point(selected.end);
            // A selection of whole lines ends at the start of the next.
            let last = if end.column == 0 && end.row > first { end.row - 1 } else { end.row };
            let start = rope.line_start_offset(first);
            let last_end = rope.line_end_offset(last);
            let left = editor.range_to_bounds(&(start..start));
            let bottom = editor.range_to_bounds(&(last_end..last_end));
            let anchor = match (left, bottom) {
                (Some(left), Some(bottom)) => point(left.left() + px(30.), bottom.bottom() + px(4.)),
                _ => editor.input_bounds().origin,
            };
            (first..last + 1, anchor)
        };
        let name = self.name.to_string();
        let prompt = cx.new(|cx| InlinePrompt::new(lines.clone(), &name, anchor, window, cx));
        let subscription = cx.subscribe_in(&prompt, window, |this, _, event: &PromptEvent, window, cx| match event {
            PromptEvent::Dismissed { refocus } => this.close_inline_prompt(*refocus, window, cx),
            PromptEvent::Change { instruction, role } => this.ask_for_change(instruction.clone(), role, window, cx),
            PromptEvent::AskInstead(instruction) => {
                let lines = this.ai.prompt.as_ref().map(|(prompt, _)| prompt.read(cx).lines.clone()).unwrap_or_default();
                this.send_to_agents(Ask::Question { prompt: instruction.clone(), lines, to: None }, window, cx);
                this.close_inline_prompt(false, window, cx);
            }
        });
        self.ai.prompt = Some((prompt, subscription));
        // The asked lines, tinted, and their mark on the scrollbar.
        let t = tokens(cx);
        let range = self.rows_range(&lines, cx);
        self.ai.backgrounds.set(vec![LineBackground::new(range.clone(), with_alpha(t.blue, 0x29))], cx);
        self.ai.ruler.set(vec![OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Full).with_color(t.blue)], cx);
        cx.notify();
    }

    /// Byte range of 0-based `lines` in the buffer.
    fn rows_range(&self, lines: &Range<usize>, cx: &App) -> Range<usize> {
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
        self.ai.working = Task::ready(());
        if self.ai.change.is_none() {
            self.ai.backgrounds.set(Vec::new(), cx);
            self.ai.ruler.set(Vec::new(), cx);
        }
        if refocus {
            self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
    }

    /// Send the prompt's lines and `instruction` to `role`'s model; its
    /// answer replaces the lines.
    fn ask_for_change(&mut self, instruction: String, role: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lines) = self.ai.prompt.as_ref().map(|(prompt, _)| prompt.read(cx).lines.clone()) else {
            return;
        };
        self.change_with_model(lines, instruction, role, window, cx);
    }

    /// Fix with AI (the quick-fix menu): 0-based `lines` changed by the
    /// Worker's model as `instruction` says, shown tinted while it works and
    /// then in place as a change to keep or undo.
    pub(super) fn fix_with_ai(&mut self, lines: Range<usize>, instruction: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.view_only {
            return;
        }
        let t = tokens(cx);
        let range = self.rows_range(&lines, cx);
        self.ai.backgrounds.set(vec![LineBackground::new(range.clone(), with_alpha(t.blue, 0x29))], cx);
        self.ai.ruler.set(vec![OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Full).with_color(t.blue)], cx);
        self.change_with_model(lines, instruction, DEFAULT_ROLE, window, cx);
    }

    /// Send 0-based `lines` and `instruction` to `role`'s model; its answer
    /// replaces the lines as an AI change. A failure shows on the open
    /// prompt card, or as a notice without one.
    fn change_with_model(&mut self, lines: Range<usize>, instruction: String, role: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().to_string();
        let place = self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let question = change_prompt(&text, &lines, &instruction, &place, crate::panes::language_for(&self.path));
        let indent: String = text.split('\n').nth(lines.start).unwrap_or_default().chars().take_while(|c| c.is_whitespace()).collect();
        let asked = cx.background_executor().spawn(async move { dove_agents::native::complete(role, SYSTEM, &question) });
        self.ai.working = cx.spawn_in(window, async move |this, cx| {
            let answer = asked.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let failed = match answer {
                    // Typed on meanwhile: the answer is about another text.
                    Ok(_) if *this.editor.read(cx).text().to_string() != text => {
                        SharedString::new_static("The file changed meanwhile. Change again.")
                    }
                    Ok(answer) => {
                        this.apply_ai_change(lines, new_lines(&answer, &indent), window, cx);
                        this.close_inline_prompt(true, window, cx);
                        return;
                    }
                    Err(err) => format!("{err:#}").into(),
                };
                match this.ai.prompt.as_ref().map(|(prompt, _)| prompt.clone()) {
                    Some(prompt) => prompt.update(cx, |prompt, cx| prompt.failed(failed, cx)),
                    None => {
                        this.close_inline_prompt(false, window, cx);
                        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, format!("Fix with AI: {failed}"));
                    }
                }
            });
        });
    }

    /// Put `new` in place of 0-based `lines`, as a change to keep or undo.
    fn apply_ai_change(&mut self, lines: Range<usize>, new: String, window: &mut Window, cx: &mut Context<Self>) {
        let rope = self.editor.read(cx).text().clone();
        let count = rope.lines_len().max(1);
        let first = lines.start.min(count - 1);
        let last = lines.end.saturating_sub(1).max(lines.start).min(count - 1);
        let start = rope.line_start_offset(first);
        let end = rope.line_end_offset(last);
        let removed: Vec<String> = rope.slice(start..end).to_string().split('\n').map(str::to_owned).collect();
        let added = if new.is_empty() { 0 } else { new.split('\n').count() };
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(start..end, cx);
            editor.replace(new.clone(), window, cx);
        });
        self.ai.change = Some(AiChange { lines: first..first + added, removed, text: new });
        self.show_ai_change(cx);
        self.on_edit(cx);
    }

    /// The change's marks: its lines on green with AI's bar, the scrollbar
    /// mark, and the gap with the old lines.
    fn show_ai_change(&mut self, cx: &mut Context<Self>) {
        let t = tokens(cx);
        match self.ai.change.as_ref().map(|change| change.lines.clone()) {
            Some(lines) => {
                let color = Role::Ai.color(&t);
                let range = self.rows_range(&lines, cx);
                if lines.is_empty() {
                    self.ai.backgrounds.set(Vec::new(), cx);
                    self.ai.gutter.set(Vec::new(), cx);
                } else {
                    self.ai.backgrounds.set(vec![LineBackground::new(range.clone(), with_alpha(t.green, 0x14))], cx);
                    self.ai.gutter.set(vec![GutterDecoration::new(range.clone()).with_color(color)], cx);
                }
                self.ai.ruler.set(vec![OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Full).with_color(color)], cx);
            }
            None => {
                self.ai.backgrounds.set(Vec::new(), cx);
                self.ai.gutter.set(Vec::new(), cx);
                self.ai.ruler.set(Vec::new(), cx);
            }
        }
        self.set_line_gaps(cx);
        cx.notify();
    }

    /// The change's lines were edited by hand: it is the user's now.
    pub(super) fn check_ai_change(&mut self, cx: &mut Context<Self>) {
        let Some(change) = self.ai.change.as_ref() else {
            return;
        };
        let rope = self.editor.read(cx).text();
        let count = rope.lines_len();
        let still = change.lines.end <= count && {
            let range = self.rows_range(&change.lines, cx);
            change.lines.is_empty() || rope.slice(range) == change.text
        };
        if !still {
            self.ai.change = None;
            self.show_ai_change(cx);
        }
    }

    /// Keep: the change stays as it is.
    pub(super) fn keep_ai_change(&mut self, cx: &mut Context<Self>) {
        self.ai.change = None;
        self.show_ai_change(cx);
    }

    /// Undo: the old lines go back.
    pub(super) fn undo_ai_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self.ai.change.take() else {
            return;
        };
        self.show_ai_change(cx);
        self.put_lines_back(&change.lines, &change.removed, window, cx);
    }

    /// Whether the change covers 0-based `line`, for Ctrl Y.
    pub(super) fn ai_change_at(&self, line: usize) -> bool {
        self.ai.covers(line)
    }

    /// The prompt card, floating under its lines.
    pub(super) fn render_inline_prompt(&self) -> Option<AnyElement> {
        let (prompt, _) = self.ai.prompt.as_ref()?;
        let anchor = prompt.clone();
        Some(PromptLayer { prompt: anchor }.into_any_element())
    }

    /// The gap over the change: its bar and the lines it replaced.
    pub(super) fn ai_change_gap(&self, panel: WeakEntity<FilePanel>, cx: &App) -> Option<LineGap> {
        let change = self.ai.change.as_ref()?;
        let line_height = f32::from(tokens(cx).editor_line_height);
        let height = BAR_HEIGHT + change.removed.len() as f32 * line_height;
        Some(LineGap::new(change.lines.start, px(height), move |_, cx| {
            let Some(this) = panel.upgrade() else {
                return div().into_any_element();
            };
            let (count, removed) = match this.read(cx).ai.change.as_ref() {
                Some(change) => (change.lines.len().max(change.removed.len()).max(1), change.removed.clone()),
                None => return div().into_any_element(),
            };
            render_ai_change(count, &removed, panel.clone(), cx)
        }))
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

/// "✦ AI changed 3 lines here · waiting for you  Undo  Keep Ctrl Y", then
/// the struck-through old lines.
fn render_ai_change(count: usize, removed: &[String], panel: WeakEntity<FilePanel>, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let color = Role::Ai.color(&t);
    let title = if count == 1 { "AI changed 1 line here".to_string() } else { format!("AI changed {count} lines here") };
    let undo = panel.clone();
    let keep = panel;
    v_flex()
        .id("ai-change")
        .w_full()
        .occlude()
        .child(
            h_flex()
                .w_full()
                .h(px(BAR_HEIGHT))
                .pl(px(57.))
                .pr(px(12.))
                .gap(px(8.))
                .bg(with_alpha(color, 0x1a))
                .font_family(t.ui_font.clone())
                .text_size(px(12.))
                .child(role_icon(Role::Ai, 13., &t).flex_none())
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                .child(div().flex_none().text_color(t.text_muted).child("waiting for you"))
                .child(div().flex_1())
                .child(Btn::new("ai-undo", "Undo").small().on_click(move |_, window, cx| {
                    let _ = undo.update(cx, |this, cx| this.undo_ai_change(window, cx));
                }))
                .child(Btn::new("ai-keep", "Keep").small().primary().kbd("Ctrl Y").on_click(move |_, _, cx| {
                    let _ = keep.update(cx, |this, cx| this.keep_ai_change(cx));
                })),
        )
        .children(removed.iter().map(|line| removed_line(line, t.editor_line_height, &t)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{change_prompt, lines_label, new_lines};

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
    }

    #[test]
    fn lines_read_as_the_card_says_them() {
        assert_eq!(lines_label(&(45..48)), "lines 46–48");
        assert_eq!(lines_label(&(45..46)), "line 46");
    }
}
