//! The prompt card: the user's photo (or initial), the question, its age and
//! a Copy (on hover) that copies the message as it was sent. The question is
//! markdown, selectable like the agent's answers; a `path:line` in inline
//! code shows as a file chip that opens there. The code the question carries ([`code_context`]:
//! the language server's declaration, lines of a file) folds into chips under
//! it, beside the attached files and images; a click unfolds one in place
//! into a code block (header with Open and Copy, the editor's syntax colours,
//! the file's line numbers, the line asked about marked, long ones cut at
//! twelve lines with "Show all"), another click folds it. Other fenced
//! blocks in a message draw as code blocks where they are.

use std::{collections::HashMap, path::Path, rc::Rc, sync::Arc, time::Instant};

use dove_agents::{AttachmentKind, Item};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, h_flex,
    highlighter::HighlightTheme,
    input::GoToDefinition,
    text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView, markdown_ast},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    AgentPanel, BLOCK_ENTER, Block,
    cards::file_chip,
    code_context::{self, FileRef, Part},
    format_age,
};
use crate::{
    chrome::hover_card::{CodeLine, highlight_lines},
    motion,
    panes::{file_icon, language_label},
    theme::Tokens,
    user,
};

/// A code row's height.
const CODE_ROW: f32 = 19.;
/// The user's photo or initial.
const USER_AVATAR: f32 = 20.;
/// How far an unfolded block rises while it fades in.
const RISE: f32 = 4.;
/// The card's hover group: its Copy shows while the card is hovered.
const CARD_GROUP: &str = "agent-prompt-card";
/// The markdown node of a file chip in the question.
const FILE_REF: &str = "dove-file-ref";

/// A prompt's parts, read from its text, with the code highlighted.
pub(super) struct PromptRow {
    pub parts: Rc<[Part]>,
    /// Each code part's lines, by part, with the theme they were coloured
    /// for.
    highlighted: HashMap<usize, (Arc<HighlightTheme>, Rc<[CodeLine]>)>,
}

impl PromptRow {
    pub(super) fn of(item: &Item) -> Option<PromptRow> {
        match item {
            Item::User { text, .. } => Some(PromptRow {
                parts: code_context::parse(text).into(),
                highlighted: HashMap::new(),
            }),
            _ => None,
        }
    }

    /// Part `ix`'s lines in `theme`'s colours, highlighted once.
    fn lines(&mut self, ix: usize, theme: &Arc<HighlightTheme>) -> Option<Rc<[CodeLine]>> {
        if let Some((coloured, lines)) = self.highlighted.get(&ix)
            && Arc::ptr_eq(coloured, theme)
        {
            return Some(lines.clone());
        }
        let part = self.parts.get(ix)?;
        let code = shown_code(part)?;
        let lines: Rc<[CodeLine]> = highlight_lines(code, editor_language(part.language()), theme).into();
        self.highlighted.insert(ix, (theme.clone(), lines.clone()));
        Some(lines)
    }
}

/// The code a part's block shows (a declaration without clangd's scope
/// line, which its header names).
fn shown_code(part: &Part) -> Option<&str> {
    match part {
        Part::Declaration { code, .. } => Some(code_context::declaration_scope(code).1),
        part => part.code(),
    }
}

/// The editor's name for a fence's language.
fn editor_language(language: &str) -> &str {
    match language {
        "rs" => "rust",
        "py" => "python",
        "js" | "jsx" | "mjs" => "javascript",
        "ts" => "typescript",
        "sh" | "shell" | "zsh" => "bash",
        "c++" | "cc" | "cxx" | "hpp" => "cpp",
        "h" => "c",
        "yml" => "yaml",
        "md" => "markdown",
        other => other,
    }
}

/// "L6", "L2–10".
fn lines_label(first: usize, last: usize) -> String {
    if first == last { format!("L{first}") } else { format!("L{first}\u{2013}{last}") }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// An element id for part `part` of item `item`.
fn part_id(name: &'static str, item: usize, part: usize) -> ElementId {
    ElementId::NamedInteger(name.into(), ((item as u64) << 16) | part as u64)
}

/// The message as it was sent, for its Copy: the question and its own code
/// blocks, without the code folded into chips under it.
fn message_text(parts: &[Part]) -> String {
    let own: Vec<Part> = parts.iter().filter(|part| !part.is_context()).cloned().collect();
    code_context::text(&own).trim().to_owned()
}

/// `text` with its line breaks kept as markdown hard breaks: a question is
/// shown as typed, where markdown would join the lines of a paragraph.
fn hard_breaks(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len() + 2 * lines.len());
    for (ix, line) in lines.iter().enumerate() {
        out.push_str(line);
        if let Some(next) = lines.get(ix + 1) {
            if !line.trim().is_empty() && !next.trim().is_empty() && !line.ends_with("  ") && !line.ends_with('\\') {
                out.push_str("  ");
            }
            out.push('\n');
        }
    }
    out
}

/// `queue_test.cpp :6` in the question.
fn file_ref_chip(id: ElementId, file: &FileRef, t: &Tokens) -> Stateful<Div> {
    let at = match file.last {
        Some(last) => format!(":{}\u{2013}{last}", file.line),
        None => format!(":{}", file.line),
    };
    let hover = t.hover_bg;
    let path = file.path.clone();
    h_flex()
        .id(id)
        .flex_none()
        .mx(px(1.))
        .gap(px(4.))
        .pl(px(5.))
        .pr(px(6.))
        .h(px(20.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .child(file_icon(Path::new(&file.path), t.text_muted, t).size(px(12.)))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(t.text_secondary)
                .child(SharedString::from(file_name(&file.path).to_owned())),
        )
        .child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(at)))
        .managed_tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
}

/// Draws inline code in the question that names a `path:line` as a file
/// chip that opens the file there. Selected with the text around it, it
/// copies as written.
struct FileRefs {
    panel: WeakEntity<AgentPanel>,
    item: usize,
    /// The text run of the question the chips are in.
    run: usize,
}

impl MarkdownPlugin for FileRefs {
    fn name(&self) -> &str {
        FILE_REF
    }

    fn parse(&self, node: &markdown_ast::Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let markdown_ast::Node::InlineCode(code) = node else {
            return None;
        };
        let file = code_context::file_ref(code.value.trim())?;
        let label = format!("{} line {}", file_name(&file.path), file.line);
        Some(MarkdownNode::new(FILE_REF, file).accessibility_label(label))
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(file) = node.data::<FileRef>().cloned() else {
            return div().into_any_element();
        };
        let at = node.source_range().map_or(0, |range| range.start);
        let id = ElementId::Name(format!("prompt-file-ref-{}-{}-{at}", self.item, self.run).into());
        let t = crate::theme::tokens(cx);
        let panel = self.panel.clone();
        file_ref_chip(id, &file, &t)
            .on_click(move |_, window, cx| {
                let _ = panel.update(cx, |this, cx| this.open_path_at(&file.path, file.line, file.col, window, cx));
            })
            .into_any_element()
    }
}

impl AgentPanel {
    pub(super) fn render_user(&mut self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        let (attachments, age) = {
            let session = session.read(cx);
            let Some(Item::User { attachments, .. }) = session.items().get(item) else {
                return div().into_any_element();
            };
            let age = session.times().get(item).copied().map(format_age).unwrap_or_default();
            (attachments.clone(), age)
        };
        // Highlight what shows: the message's own blocks, and the chips
        // unfolded.
        let theme = cx.theme().highlight_theme.clone();
        let open: Vec<usize> = self
            .context_open
            .keys()
            .filter(|(ix, _)| *ix == item)
            .map(|(_, part)| *part)
            .collect();
        let Some(prompt) = self.rows.get_mut(item).and_then(|row| row.prompt.as_mut()) else {
            return div().into_any_element();
        };
        let mut lines: Vec<Option<Rc<[CodeLine]>>> = vec![None; prompt.parts.len()];
        for (ix, slot) in lines.iter_mut().enumerate() {
            let part = &prompt.parts[ix];
            if matches!(part, Part::Code { .. }) || (part.is_context() && open.contains(&ix)) {
                *slot = prompt.lines(ix, &theme);
            }
        }
        let parts = prompt.parts.clone();

        let head = self.render_question(item, &parts, &lines, t, cx);
        let message = message_text(&parts);
        let (muted, hover) = (t.text_muted, t.text);
        let copy = div()
            .id(ElementId::NamedInteger("prompt-copy".into(), item as u64))
            .flex_none()
            .cursor_pointer()
            .text_color(muted)
            .invisible()
            .group_hover(CARD_GROUP, |style| style.visible())
            .hover(move |this| this.text_color(hover))
            .child(Icon::new(IconName::Copy).size(px(12.)))
            .managed_tooltip(|window, cx| Tooltip::new("Copy the message").build(window, cx))
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(message.clone())));
        let mut chips: Vec<AnyElement> = parts
            .iter()
            .enumerate()
            .filter(|(_, part)| part.is_context())
            .map(|(ix, part)| self.context_chip(item, ix, part, open.contains(&ix), t, cx))
            .collect();
        chips.extend(attachments.iter().enumerate().map(|(ix, attachment)| {
            let path = attachment.path.clone();
            let id = ElementId::NamedInteger("agent-attachment".into(), ((item as u64) << 8) | ix as u64);
            let chip = match attachment.kind {
                AttachmentKind::Image => {
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    h_flex()
                        .flex_none()
                        .gap(px(6.))
                        .pl(px(2.))
                        .pr(px(7.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .bg(t.pill_bg)
                        .child(
                            img(path.clone())
                                .size(px(18.))
                                .rounded(px(4.))
                                .object_fit(ObjectFit::Cover),
                        )
                        .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(SharedString::from(name)))
                }
                AttachmentKind::File => file_chip(&path, None, t),
            };
            chip.id(id)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_path(&path, window, cx)))
                .into_any_element()
        }));
        let blocks: Vec<AnyElement> = parts
            .iter()
            .enumerate()
            .filter(|(ix, part)| part.is_context() && open.contains(ix))
            .filter_map(|(ix, part)| {
                let block = self.code_block(item, ix, part, &parts, lines[ix].as_ref()?, t, cx);
                Some(self.unfolding(item, ix, block, cx))
            })
            .collect();

        let face = div()
            .flex_none()
            .size(px(USER_AVATAR))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(t.raised_bg)
            .text_size(px(10.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_secondary)
            .child(user::letter());
        v_flex()
            .group(CARD_GROUP)
            .w_full()
            .gap(px(8.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(12.))
            .bg(t.pill_bg.opacity(0.6))
            .border_1()
            .border_color(t.border)
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .child(face)
                    .child(head)
                    .child(
                        h_flex()
                            .flex_none()
                            .h(px(21.))
                            .gap(px(8.))
                            .child(copy)
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(age)),
                    ),
            )
            .when(!chips.is_empty(), |this| {
                this.child(h_flex().flex_wrap().gap(px(6.)).pl(px(30.)).children(chips))
            })
            .when(!blocks.is_empty(), |this| this.child(v_flex().gap(px(8.)).pl(px(30.)).children(blocks)))
            .into_any_element()
    }

    /// The question: its text, and the message's own code blocks where they
    /// are.
    fn render_question(
        &self,
        item: usize,
        parts: &[Part],
        lines: &[Option<Rc<[CodeLine]>>],
        t: &Tokens,
        cx: &Context<Self>,
    ) -> Div {
        let mut column = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .text_size(px(13.5))
            .line_height(px(21.))
            .text_color(t.text);
        let mut text = String::new();
        let mut run = 0;
        let flush = |text: &mut String, column: Div, run: &mut usize| -> Div {
            let source = hard_breaks(text.trim_matches('\n'));
            text.clear();
            if source.trim().is_empty() {
                return column;
            }
            *run += 1;
            column.child(self.question_text(item, *run, source, cx))
        };
        for (ix, part) in parts.iter().enumerate() {
            match part {
                Part::Text(part) => text.push_str(part),
                Part::Code { .. } => {
                    column = flush(&mut text, column, &mut run);
                    if let Some(lines) = &lines[ix] {
                        column = column.child(div().py(px(4.)).child(self.code_block(item, ix, part, parts, lines, t, cx)));
                    }
                }
                Part::Declaration { .. } | Part::Lines(_) => {}
            }
        }
        flush(&mut text, column, &mut run)
    }

    /// Run `run` of the question's text, as markdown that selects and copies
    /// like the agent's answers.
    fn question_text(&self, item: usize, run: usize, source: String, cx: &Context<Self>) -> AnyElement {
        div()
            .w_full()
            .min_w_0()
            .child(
                TextView::markdown(part_id("prompt-text", item, run), SharedString::from(source))
                    .selectable(true)
                    .plugin(FileRefs {
                        panel: cx.entity().downgrade(),
                        item,
                        run,
                    }),
            )
            .into_any_element()
    }

    /// A folded (or unfolded) piece of code under the question: a click
    /// unfolds or folds it.
    fn context_chip(&self, item: usize, ix: usize, part: &Part, open: bool, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let hover = t.hover_bg;
        let chip = h_flex()
            .id(part_id("prompt-context-chip", item, ix))
            .flex_none()
            .gap(px(6.))
            .h(px(24.))
            .pl(px(7.))
            .pr(px(6.))
            .rounded(px(7.))
            .border_1()
            .border_color(if open { t.accent_border } else { t.border_strong })
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_context(item, ix, cx)));
        let chip = match part {
            Part::Declaration { code, .. } => {
                let shown = code_context::declaration_scope(code).1;
                let first = shown.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
                chip.child(Icon::new(IconName::Braces).size(px(12.)).text_color(t.text_muted))
                    .child(
                        div()
                            .max_w(px(280.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(first.to_owned())),
                    )
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("declaration"))
            }
            Part::Lines(excerpt) => chip
                .child(file_icon(Path::new(&excerpt.path), t.text_muted, t).size(px(12.)))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(file_name(&excerpt.path).to_owned())),
                )
                .child(
                    div()
                        .pl(px(4.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(SharedString::from(lines_label(excerpt.first, excerpt.last))),
                ),
            Part::Text(_) | Part::Code { .. } => chip,
        };
        chip.child(
            Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                .size(px(11.))
                .text_color(t.text_muted),
        )
        .into_any_element()
    }

    /// A code block: a header with what it is, Open and Copy; the code in
    /// the editor's colours, with the file's line numbers and the line asked
    /// about marked; "Show all" under a long one cut short.
    #[allow(clippy::too_many_arguments)]
    fn code_block(
        &self,
        item: usize,
        ix: usize,
        part: &Part,
        parts: &[Part],
        lines: &Rc<[CodeLine]>,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (icon, title, source, first, marked, open): (Icon, SharedString, String, Option<usize>, Option<usize>, Option<FileRef>) =
            match part {
                Part::Declaration { code, .. } => {
                    let source = match code_context::declaration_scope(code).0 {
                        Some(scope) => format!("from the language server \u{b7} in {scope}"),
                        None => "from the language server".to_owned(),
                    };
                    (
                        Icon::new(IconName::Braces).text_color(t.text_muted),
                        "Declaration".into(),
                        source,
                        None,
                        None,
                        code_context::usage(parts),
                    )
                }
                Part::Lines(excerpt) => {
                    let folder = Path::new(&excerpt.path)
                        .parent()
                        .map(|parent| parent.to_string_lossy().replace('\\', "/"))
                        .filter(|parent| !parent.is_empty());
                    let lines = if excerpt.first == excerpt.last {
                        format!("line {}", excerpt.first)
                    } else {
                        format!("lines {}\u{2013}{}", excerpt.first, excerpt.last)
                    };
                    let source = match folder {
                        Some(folder) => format!("{folder}/ \u{b7} {lines}"),
                        None => lines,
                    };
                    let line = excerpt.marked.unwrap_or(excerpt.first);
                    (
                        file_icon(Path::new(&excerpt.path), t.text_muted, t),
                        file_name(&excerpt.path).to_owned().into(),
                        source,
                        Some(excerpt.first),
                        excerpt.marked.map(|marked| marked - excerpt.first),
                        Some(FileRef {
                            path: excerpt.path.clone(),
                            line,
                            col: 0,
                            last: None,
                        }),
                    )
                }
                Part::Code { language, .. } => {
                    let label = language_label(editor_language(language));
                    let source = if label == "Plain Text" { language.clone() } else { label.to_owned() };
                    (Icon::new(IconName::Code).text_color(t.text_muted), "Code".into(), source, None, None, None)
                }
                Part::Text(_) => return div().into_any_element(),
            };
        let declaration = matches!(part, Part::Declaration { .. });
        let all = self.context_all.contains(&(item, ix));
        let rows = code_context::shown_rows(lines.len(), marked, all);
        let cut = rows.len() < lines.len();
        let copy = shown_code(part).unwrap_or_default().to_owned();
        let (muted, hover) = (t.text_muted, t.text);

        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(12.))
            .h(px(32.))
            .border_b_1()
            .border_color(t.border)
            .child(icon.size(px(12.)))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_secondary)
                    .child(title),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(11.5))
                    .text_color(t.line_number)
                    .child(SharedString::from(source)),
            )
            .child(div().flex_1())
            .when_some(open, |this, place| {
                this.child(
                    h_flex()
                        .id(part_id("prompt-code-open", item, ix))
                        .flex_none()
                        .gap(px(4.))
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |this| this.text_color(hover))
                        .child(div().text_size(px(11.5)).child("Open"))
                        .child(Icon::new(IconName::ExternalLink).size(px(11.)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            if declaration {
                                this.open_definition(place.clone(), window, cx);
                            } else {
                                this.open_path_at(&place.path, place.line, 0, window, cx);
                            }
                        })),
                )
                .child(div().w(px(4.)))
            })
            .child(
                div()
                    .id(part_id("prompt-code-copy", item, ix))
                    .flex_none()
                    .cursor_pointer()
                    .text_color(muted)
                    .hover(move |this| this.text_color(hover))
                    .child(Icon::new(IconName::Copy).size(px(12.)))
                    .managed_tooltip(|window, cx| Tooltip::new("Copy the code").build(window, cx))
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
            );

        // The gutter fits the widest number shown.
        let gutter = first.map(|first| {
            let digits = (first + rows.end.saturating_sub(1)).to_string().len().max(2);
            px(digits as f32 * 7.5)
        });
        let accent = t.accent;
        let body = v_flex()
            .w_full()
            .py(px(8.))
            .overflow_hidden()
            .font_family(t.mono_font.clone())
            .text_size(px(12.))
            .line_height(px(CODE_ROW))
            .children(rows.clone().map(|row| {
                let (text, highlights) = lines[row].clone();
                let is_marked = marked == Some(row);
                h_flex()
                    .relative()
                    .w_full()
                    .h(px(CODE_ROW))
                    .flex_none()
                    .when(is_marked, |this| {
                        this.bg(accent.opacity(0.10))
                            .child(div().absolute().left_0().top_0().bottom_0().w(px(2.)).bg(accent))
                    })
                    .when_some(gutter.zip(first), |this, (gutter, first)| {
                        this.child(
                            div()
                                .flex_none()
                                .w(gutter)
                                .ml(px(12.))
                                .mr(px(16.))
                                .flex()
                                .justify_end()
                                .text_color(if is_marked { t.text_secondary } else { t.line_number })
                                .child(SharedString::from((first + row).to_string())),
                        )
                    })
                    .when(gutter.is_none(), |this| this.pl(px(12.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(t.text)
                            .child(StyledText::new(text).with_highlights(highlights)),
                    )
            }));
        let total = lines.len();
        v_flex()
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .bg(t.well_bg)
            .overflow_hidden()
            .child(header)
            .child(body)
            .when(cut, |this| {
                this.child(
                    div()
                        .id(part_id("prompt-code-all", item, ix))
                        .w_full()
                        .px(px(12.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(t.border)
                        .text_size(px(11.5))
                        .text_color(muted)
                        .cursor_pointer()
                        .hover(move |this| this.text_color(hover))
                        .child(SharedString::from(format!("Show all {total} lines")))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.context_all.insert((item, ix));
                            this.remeasure_where(|block| *block == Block::User(item), cx);
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    /// `block`, rising in while it is newly unfolded (at once without
    /// motion).
    fn unfolding(&self, item: usize, ix: usize, block: AnyElement, cx: &App) -> AnyElement {
        let enter = motion::duration(BLOCK_ENTER, cx);
        match self.context_open.get(&(item, ix)) {
            Some(opened) if opened.elapsed() < enter => div()
                .relative()
                .child(block)
                .with_animation(part_id("prompt-code-in", item, ix), Animation::new(enter), |block, t| {
                    let eased = 1. - (1. - t).powi(3);
                    block.opacity(eased).top(px(-RISE * (1. - eased)))
                })
                .into_any_element(),
            _ => block,
        }
    }

    /// Unfold part `ix` of prompt `item`, or fold it again.
    fn toggle_context(&mut self, item: usize, ix: usize, cx: &mut Context<Self>) {
        if self.context_open.remove(&(item, ix)).is_none() {
            self.context_open.insert((item, ix), Instant::now());
        }
        self.remeasure_where(|block| *block == Block::User(item), cx);
        cx.notify();
    }

    /// `path` as the question names it (relative to the agent's folder,
    /// `/`-separated) as the editor keys its files.
    fn file_path(&self, path: &str) -> std::path::PathBuf {
        self.absolute(&Path::new(path).components().collect::<std::path::PathBuf>())
    }

    /// Open `path` (relative to the agent's folder) at 1-based `line`:`col`
    /// (0: the line's start).
    fn open_path_at(&self, path: &str, line: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.file_path(path);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.open_file_at(path, line as u32, col as u32, window, cx)
            });
        });
    }

    /// Open the declaration: the file where the symbol is used, at its name,
    /// then the editor's go to definition from there (which stays put when
    /// the language server doesn't know it).
    fn open_definition(&self, usage: FileRef, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.file_path(&usage.path);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let opened = workspace.update(cx, |workspace, cx| {
                workspace.open_file_at(path, usage.line as u32, usage.col as u32, window, cx)
            });
            if opened.is_ok() && usage.col > 0 {
                // A pane opened just now puts its cursor there once it has
                // drawn; go from there.
                window.on_next_frame(|window, cx| window.dispatch_action(Box::new(GoToDefinition), cx));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn copy_takes_the_message_without_the_folded_code() {
        let sent = code_context::text(&[
            Part::Text("Explain `queue`, used at `src/a.cpp:6`.\n".into()),
            Part::Code { language: "rust".into(), code: "fn a() {}".into() },
            Part::Text("Thanks".into()),
            Part::Declaration { language: "cpp".into(), code: "int queue;".into() },
        ]);
        assert_eq!(
            message_text(&code_context::parse(&sent)),
            "Explain `queue`, used at `src/a.cpp:6`.\n```rust\nfn a() {}\n```\nThanks"
        );
        assert_eq!(message_text(&code_context::parse("  just text\n")), "just text");
    }

    #[test]
    fn typed_lines_stay_lines() {
        assert_eq!(hard_breaks("one\ntwo\n\nthree"), "one  \ntwo\n\nthree");
        assert_eq!(hard_breaks("kept  \nas\\\nis"), "kept  \nas\\\nis");
        assert_eq!(hard_breaks("- a\r\n- b"), "- a  \n- b");
        assert_eq!(hard_breaks(""), "");
    }
}
