//! Code to the agents. Every way the editor hands code to the agents (the
//! selection toolbar's Ask, Fix, Explain and Give to an agent, the
//! right-click menus' AI rows, "Ask about this file", "Add to chat" and the
//! hunk menu's "Ask Worker why") goes through [`FilePanel::send_to_agents`],
//! which names the code (file, lines, text) and passes it to the agents
//! panel: into the open task's composer, as a message to the open task, to
//! one of its agents, or as a new task.

use std::ops::Range;

use gpui_kit::component::input::RopeExt as _;
use gpui_kit::*;

use super::FilePanel;
use crate::panes::agents_panel::{self, CodeRef};

/// What to do with the code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    /// Into the open task's composer, to ask about it there.
    AddToChat,
    /// "Ask AI about this": the composer, with the code and the question
    /// started.
    AboutCode,
    Fix,
    Explain,
    /// Tests for the symbol at the cursor, as a new task.
    WriteTests,
    /// A new task with the code.
    NewTask,
    /// To one agent of the open task, by its runtime name.
    GiveTo(SharedString),
    /// Ask the agent of change `ix` why it made it.
    WhyAgent(usize),
    /// The whole file, into the composer.
    File,
    /// A question about 0-based `lines` (the hover card's Explain, Fix now
    /// and Ask Worker; Ctrl+I's "Ask instead"), to one agent by its
    /// runtime name when `to` is set.
    Question {
        prompt: String,
        lines: Range<usize>,
        to: Option<SharedString>,
    },
}

/// The identifier around byte `offset` of `text`, if the offset is on one.
pub(crate) fn word_at(text: &str, offset: usize) -> Option<Range<usize>> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let offset = offset.min(text.len());
    let start = text[..offset].char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(offset, |(ix, _)| ix);
    let end = text[offset..].char_indices().find(|(_, c)| !is_word(*c)).map_or(text.len(), |(ix, _)| offset + ix);
    (start < end && !text[start..end].starts_with(|c: char| c.is_ascii_digit())).then_some(start..end)
}

/// 1-based first and last line of byte `range` in a text whose line
/// starts are `line_of(offset)`: a selection of whole lines ends at the
/// start of the next one, which is not part of it.
pub(crate) fn lines_of(first: usize, end_row: usize, end_column: usize) -> (u32, u32) {
    let first = first as u32 + 1;
    let last = if end_column == 0 && end_row as u32 + 1 > first { end_row as u32 } else { end_row as u32 + 1 };
    (first, last.max(first))
}

impl FilePanel {
    /// The selection as the agents name it ("gutter.rs 46–48"), `None`
    /// without one. The agents panel shows it on its composer.
    pub fn selection_ref(&self, cx: &App) -> Option<CodeRef> {
        if self.load_error.is_some() {
            return None;
        }
        if self.rendered {
            if let Some(popup) = &self.rendered_selection_popup {
                return Some(self.rendered_code_ref(popup.text.clone(), popup.lines));
            }
            let text = self.rendered_view.as_ref()?.read(cx).selected_text().trim().to_string();
            return (!text.is_empty()).then(|| self.rendered_code_ref(text, self.rendered_selected_lines(cx)));
        }
        let editor = self.editor.read(cx);
        let range = editor.selected_range();
        if range.is_empty() {
            return None;
        }
        let rope = editor.text();
        let start = rope.offset_to_point(range.start);
        let end = rope.offset_to_point(range.end);
        Some(CodeRef {
            path: self.path.clone(),
            lines: Some(lines_of(start.row, end.row, end.column)),
            text: Some(editor.selected_text().to_string()),
        })
    }

    /// The code an action is about: the selection, else the cursor's line.
    fn code_at_cursor(&self, cx: &App) -> CodeRef {
        if let Some(selection) = self.selection_ref(cx) {
            return selection;
        }
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let row = rope.offset_to_point(editor.cursor()).row;
        let start = rope.line_start_offset(row);
        let end = rope.line_end_offset(row);
        CodeRef { path: self.path.clone(), lines: Some((row as u32 + 1, row as u32 + 1)), text: Some(rope.slice(start..end).to_string()) }
    }

    /// 0-based `lines` as the agents name them.
    fn code_on_lines(&self, lines: &Range<usize>, cx: &App) -> CodeRef {
        let rope = self.editor.read(cx).text();
        let max = rope.lines_len().saturating_sub(1);
        let first = lines.start.min(max);
        let last = lines.end.saturating_sub(1).max(lines.start).min(max);
        CodeRef {
            path: self.path.clone(),
            lines: Some((first as u32 + 1, last as u32 + 1)),
            text: Some(rope.slice(rope.line_start_offset(first)..rope.line_end_offset(last)).to_string()),
        }
    }

    /// The identifier at the cursor ("spawn"), for "Explain spawn" and `DOVE_SYMBOL`.
    pub(crate) fn symbol_at_cursor(&self, cx: &App) -> Option<SharedString> {
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let row = rope.offset_to_point(editor.cursor()).row;
        let start = rope.line_start_offset(row);
        let line = rope.slice(start..rope.line_end_offset(row)).to_string();
        let range = word_at(&line, editor.cursor() - start)?;
        Some(line[range].to_string().into())
    }

    /// The byte range of the symbol under the cursor.
    pub(super) fn symbol_range_at_cursor(&self, cx: &App) -> Option<Range<usize>> {
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let row = rope.offset_to_point(editor.cursor()).row;
        let start = rope.line_start_offset(row);
        let line = rope.slice(start..rope.line_end_offset(row)).to_string();
        let range = word_at(&line, editor.cursor() - start)?;
        Some(start + range.start..start + range.end)
    }

    /// What the code is called in a prompt: the symbol when there is no
    /// selection ("`spawn`"), else "this code".
    fn subject(&self, cx: &App) -> String {
        match (self.selection_ref(cx), self.symbol_at_cursor(cx)) {
            (None, Some(symbol)) => format!("`{symbol}`"),
            _ => "this code".to_string(),
        }
    }

    /// Hand code to the agents as `ask` says. The agents panel shows the
    /// result.
    pub(crate) fn send_to_agents(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        let subject = self.subject(cx);
        // Explain answers right under the code; Continue in chat goes on there.
        if ask == Ask::Explain && self.load_error.is_none() && !self.rendered {
            self.explain_selection(format!("Explain {subject}."), cx);
            return;
        }
        let code = self.code_at_cursor(cx);
        let (prompt, code) = match &ask {
            Ask::AddToChat | Ask::AboutCode => (String::new(), code),
            Ask::Fix => (format!("Fix {subject}."), code),
            Ask::Explain => (format!("Explain {subject}."), code),
            Ask::WriteTests => (format!("Write tests for {subject}."), code),
            Ask::NewTask => (String::new(), code),
            Ask::GiveTo(_) => (format!("Look at {subject} next."), code),
            Ask::WhyAgent(ix) => {
                let Some(hunk) = self.agent_changes.hunks().get(*ix) else {
                    return;
                };
                let lines = &hunk.placed.lines;
                let (first, last) = (lines.start as u32 + 1, lines.end.max(lines.start + 1) as u32);
                let rope = self.editor.read(cx).text();
                let start = rope.line_start_offset(lines.start.min(rope.lines_len().saturating_sub(1)));
                let end =
                    if lines.is_empty() { start } else { rope.line_end_offset((lines.end - 1).min(rope.lines_len().saturating_sub(1))) };
                let code = CodeRef { path: self.path.clone(), lines: Some((first, last)), text: Some(rope.slice(start..end).to_string()) };
                (
                    format!(
                        "Why did you change {}?",
                        if first == last { format!("line {first}") } else { format!("lines {first}–{last}") }
                    ),
                    code,
                )
            }
            Ask::File => (String::new(), CodeRef { path: self.path.clone(), lines: None, text: None }),
            Ask::Question { prompt, lines, .. } => (prompt.clone(), self.code_on_lines(lines, cx)),
        };
        let to_agent = match &ask {
            Ask::WhyAgent(ix) => self.agent_changes.hunks().get(*ix).map(|hunk| SharedString::from(hunk.agent.to_string())),
            Ask::Question { to, .. } => to.clone(),
            _ => None,
        };
        // After this pane's update: the agents panel reads the panes.
        window.defer(cx, move |window, cx| match ask {
            Ask::AddToChat | Ask::AboutCode | Ask::File => agents_panel::add_context(code, window, cx),
            Ask::Fix | Ask::Explain | Ask::Question { to: None, .. } => agents_panel::ask(prompt, Some(code), window, cx),
            Ask::WriteTests | Ask::NewTask => agents_panel::give_to_agent(prompt, Some(code), window, cx),
            Ask::GiveTo(agent) => agents_panel::give_to(agent, prompt, Some(code), window, cx),
            Ask::WhyAgent(_) | Ask::Question { to: Some(_), .. } => {
                if let Some(agent) = to_agent {
                    agents_panel::give_to(agent, prompt, Some(code), window, cx);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{lines_of, word_at};

    #[test]
    fn the_word_under_the_cursor_is_an_identifier() {
        let line = "        let task = cx.spawn(async move |cx| {";
        let at = line.find("spawn").unwrap() + 2;
        assert_eq!(&line[word_at(line, at).unwrap()], "spawn");
        assert_eq!(&line[word_at(line, line.find("spawn").unwrap()).unwrap()], "spawn");
        assert_eq!(word_at(line, 2), None);
        assert_eq!(word_at("x = 150;", 5), None);
        assert_eq!(&"cx.spawn"[word_at("cx.spawn", 8).unwrap()], "spawn");
    }

    #[test]
    fn whole_lines_selected_end_on_their_last_line() {
        // Rows 45..48 selected to the start of row 48: lines 46-48.
        assert_eq!(lines_of(45, 48, 0), (46, 48));
        assert_eq!(lines_of(45, 47, 30), (46, 48));
        assert_eq!(lines_of(45, 45, 0), (46, 46));
    }
}
