//! The quick-fix menu ("Editor · more interactions", Quick fix): under the
//! line with a problem, the problem as its bold first line, the language
//! server's fixes, then "Fix with AI", "Wait for Worker" while an agent is
//! working on the file, and "Ignore on this line" where the language has a
//! way to say so. The same card and rows as every drawn menu (`kit::menu`).
//!
//! Opened from a file pane (Ctrl+., the lightbulb, the inline diagnostic
//! pill, or Show code actions). It reads the problem under the cursor from
//! the problems store, asks the file's server for code actions there and
//! applies the one picked; the AI rows go back to the pane as events.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use dove_build::Severity;
use dove_lsp::lsp_types as lsp;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{EditorState, Position, Rope, RopeExt as _},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    chrome::floating::{self, Afloat},
    kit::Role,
    lsp::LspDocument,
    motion,
    panes::{
        agent::code_context::Part,
        problems,
    },
    theme::{Tokens, tokens},
};

const WIDTH: f32 = 330.;
/// The most fixes listed.
const MAX_ACTIONS: usize = 8;
const FADE_IN: Duration = Duration::from_millis(120);
/// Lines of code around the problem given to the agent.
const CONTEXT_LINES: usize = 4;

/// The problem the popover is for, in the editor's text.
#[derive(Clone)]
struct Target {
    range: Range<usize>,
    /// 1-based.
    line: u32,
    /// 1-based; 0 when the tool gave none.
    col: u32,
    message: SharedString,
    severity: Severity,
    source: &'static str,
    code: Option<String>,
}

/// What a file pane hands the popover.
pub struct QuickFixRequest {
    pub editor: Entity<EditorState>,
    pub path: PathBuf,
    /// The path as the agent should read it (relative to the project).
    pub place: String,
    /// The fence language for the code ("cpp").
    pub language: &'static str,
    pub doc: Option<Rc<LspDocument>>,
}

/// An agent working on the file right now, for "Wait for Worker".
#[derive(Clone, Debug, PartialEq)]
pub struct WorkingAgent {
    pub role: Role,
    /// The runtime's name for it.
    pub agent: Arc<str>,
    /// What it is doing ("editing gutter.rs"), for "it's editing gutter.rs
    /// now".
    pub activity: Option<SharedString>,
}

pub enum QuickFixEvent {
    /// Closed; `refocus` when the editor should get focus back.
    Dismissed { refocus: bool },
    /// Fix with AI: change 0-based `lines` by `instruction`, in place.
    FixWithAi { lines: Range<usize>, instruction: String },
    /// Wait for the agent: leave the problem on 0-based `line` to it.
    Wait { agent: WorkingAgent, line: usize, message: SharedString },
}

/// A row of the menu, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// The server's fix at this index.
    Action(usize),
    FixWithAi,
    Wait,
    Ignore,
}

/// How a language says "ignore this problem on this line".
#[derive(Clone, Debug, PartialEq, Eq)]
struct Ignore {
    /// What is written: on its own line above (indented like the line), or
    /// at the end of the line.
    text: String,
    above: bool,
    /// The muted hint after the row's label ("#[allow]").
    hint: &'static str,
}

pub struct QuickFix {
    focus_handle: FocusHandle,
    request: QuickFixRequest,
    target: Option<Target>,
    actions: Vec<lsp::CodeAction>,
    /// Fix with AI is offered (the file pane takes it).
    ai: bool,
    /// The agent working on the file, for Wait.
    agent: Option<WorkingAgent>,
    ignore: Option<Ignore>,
    /// Over `rows()`.
    highlight: usize,
    /// Window coordinates of the popover's top left.
    anchor: Point<Pixels>,
    closed: bool,
    _fetch: Option<Task<()>>,
    afloat: Afloat,
}

impl EventEmitter<QuickFixEvent> for QuickFix {}

impl Focusable for QuickFix {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl QuickFix {
    /// A menu for the problem under the editor's cursor (or the selection
    /// when there is none), under its line from the gutter's edge. It takes
    /// focus.
    pub fn new(request: QuickFixRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let target = target_at(&request.path, &request.editor, cx);
        let (rope, range, anchor) = {
            let editor = request.editor.read(cx);
            let rope = editor.text().clone();
            let range = target
                .as_ref()
                .map(|target| target.range.clone())
                .unwrap_or_else(|| editor.selected_range());
            let row = rope.offset_to_point(range.start).row;
            let line_start = rope.line_start_offset(row);
            // Off screen (scrolled away): the editor's top left.
            let bounds = editor
                .range_to_bounds(&(line_start..line_start))
                .unwrap_or_else(|| Bounds::new(editor.input_bounds().origin, size(px(0.), px(0.))));
            // The card starts 24px into the gutter (33 left of the code),
            // 2px under the line.
            (rope, range, point(bounds.left() - px(33.), bounds.bottom() + px(2.)))
        };
        let ignore = target
            .as_ref()
            .and_then(|target| ignore_for(request.language, target.source, target.code.as_deref()));
        let fetch = request.doc.as_ref().map(|doc| {
            let actions = doc.code_actions(&rope, range, cx);
            cx.spawn(async move |this, cx| {
                let actions = match actions.await {
                    Ok(actions) => actions,
                    Err(err) => {
                        log::debug!("code actions failed: {err:#}");
                        return;
                    }
                };
                let _ = this.update(cx, |this, cx| {
                    this.actions = actions.into_iter().take(MAX_ACTIONS).collect();
                    this.highlight = 0;
                    cx.notify();
                });
            })
        });
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            focus_handle,
            request,
            target,
            actions: Vec::new(),
            ai: false,
            agent: None,
            ignore,
            highlight: 0,
            anchor,
            closed: false,
            _fetch: fetch,
            afloat: floating::enter(floating::Kind::QuickFix, window, cx),
        }
    }

    /// Offer Fix with AI, and Wait for `agent` when one is working on the
    /// file; the pane that opened the menu takes their events.
    pub fn offer(&mut self, agent: Option<WorkingAgent>, cx: &mut Context<Self>) {
        self.ai = true;
        self.agent = agent.filter(|_| self.target.is_some());
        cx.notify();
    }

    pub fn anchor(&self) -> Point<Pixels> {
        self.anchor
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = (0..self.actions.len()).map(Row::Action).collect();
        if self.ai {
            rows.push(Row::FixWithAi);
        }
        if self.agent.is_some() {
            rows.push(Row::Wait);
        }
        if self.ignore.is_some() {
            rows.push(Row::Ignore);
        }
        rows
    }

    fn dismiss(&mut self, refocus: bool, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.closed = true;
        cx.emit(QuickFixEvent::Dismissed { refocus });
    }

    fn activate(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        match row {
            Row::Action(ix) => {
                if let Some(action) = self.actions.get(ix).cloned() {
                    self.apply(action, cx);
                }
            }
            Row::FixWithAi => {
                let (lines, instruction) = self.fix_instruction(cx);
                cx.emit(QuickFixEvent::FixWithAi { lines, instruction });
                self.dismiss(false, cx);
            }
            Row::Wait => {
                if let (Some(agent), Some(target)) = (self.agent.clone(), self.target.as_ref()) {
                    let event = QuickFixEvent::Wait { agent, line: target.line as usize - 1, message: target.message.clone() };
                    cx.emit(event);
                }
                self.dismiss(true, cx);
            }
            Row::Ignore => {
                self.write_ignore(window, cx);
                self.dismiss(true, cx);
            }
        }
    }

    fn apply(&mut self, action: lsp::CodeAction, cx: &mut Context<Self>) {
        let Some(doc) = self.request.doc.clone() else {
            return;
        };
        let title = action.title.clone();
        let task = doc.perform(action, cx);
        cx.spawn(async move |_, _| {
            if let Err(err) = task.await {
                log::warn!("{title}: {err:#}");
            }
        })
        .detach();
        self.dismiss(true, cx);
    }

    /// The lines to fix and what the model is told: the problem with its
    /// source and code, or the selection without one.
    fn fix_instruction(&self, cx: &App) -> (Range<usize>, String) {
        let editor = self.request.editor.read(cx);
        let rope = editor.text();
        match &self.target {
            Some(target) => {
                let row = target.line as usize - 1;
                let code = target.code.as_deref().map(|code| format!(" {code}")).unwrap_or_default();
                let place = &self.request.place;
                let at = if target.col > 0 { format!("{place}:{}:{}", target.line, target.col) } else { format!("{place}:{}", target.line) };
                let instruction = format!(
                    "Fix this {}{code} from {} at `{at}`: {}",
                    target.severity.label(),
                    target.source,
                    target.message
                );
                (row..row + 1, instruction)
            }
            None => {
                let first = rope.offset_to_point(editor.selected_range().start).row;
                let last = rope.offset_to_point(editor.selected_range().end).row;
                (first..last + 1, "Fix what is wrong with these lines".to_string())
            }
        }
    }

    /// Ignore on this line: the language's marker above the line or at its
    /// end.
    fn write_ignore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(ignore), Some(target)) = (self.ignore.clone(), self.target.as_ref()) else {
            return;
        };
        let row = target.line as usize - 1;
        self.request.editor.update(cx, |editor, cx| {
            let rope = editor.text().clone();
            let (at, text) = if ignore.above {
                let line = rope.slice_line(row).to_string();
                let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
                (rope.line_start_offset(row), format!("{indent}{}\n", ignore.text))
            } else {
                (rope.line_end_offset(row), format!("  {}", ignore.text))
            };
            editor.set_selected_range(at..at, cx);
            editor.replace(text, window, cx);
        });
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows();
        let count = rows.len().max(1);
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(true, cx),
            "down" => {
                self.highlight = (self.highlight + 1) % count;
                cx.notify();
            }
            "up" => {
                self.highlight = (self.highlight + count - 1) % count;
                cx.notify();
            }
            "enter" => {
                if let Some(row) = rows.get(self.highlight) {
                    self.activate(*row, window, cx);
                }
            }
            "tab" if self.ai => self.activate(Row::FixWithAi, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, ix: usize, row: Row, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let highlighted = self.highlight == ix;
        let (icon, icon_size, icon_color, label, label_color, hint): (Option<IconName>, f32, Hsla, SharedString, Hsla, Option<SharedString>) =
            match row {
                Row::Action(action) => {
                    let title = self.actions.get(action).map(|action| action.title.clone()).unwrap_or_default();
                    (Some(IconName::WandSparkles), 14., t.text_secondary, title.into(), t.text, None)
                }
                Row::FixWithAi => (Some(IconName::Sparkles), 13., t.purple, "Fix with AI".into(), t.purple, None),
                Row::Wait => {
                    let agent = self.agent.as_ref();
                    let role = agent.map_or(Role::Worker, |agent| agent.role);
                    let hint = agent.and_then(|agent| agent.activity.as_ref()).map(|activity| format!("it's {} now", lower_first(activity)));
                    let label = format!("Wait for {}", role.label());
                    (Some(role.icon()), if role == Role::Worker { 13. } else { 15. }, role.color(t), label.into(), t.text, hint.map(Into::into))
                }
                Row::Ignore => {
                    let hint = self.ignore.as_ref().map(|ignore| SharedString::new_static(ignore.hint));
                    (None, 14., t.text_secondary, "Ignore on this line".into(), t.text, hint)
                }
            };
        h_flex()
            .id(("quick-fix-row", ix))
            .w_full()
            .flex_none()
            .h(px(26.))
            .px(px(9.))
            .gap(px(9.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(highlighted, |this| this.bg(t.veil(0x17)))
            .child(match icon {
                Some(icon) => Icon::new(icon).flex_none().size(px(icon_size)).text_color(icon_color).into_any_element(),
                None => div().flex_none().w(px(14.)).into_any_element(),
            })
            .child(div().flex_none().text_size(px(12.5)).text_color(label_color).whitespace_nowrap().child(label))
            .when_some(hint, |this, hint| {
                this.child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(hint))
            })
            .child(div().flex_1())
            .when(highlighted, |this| {
                this.child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child("Enter"),
                )
            })
            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                if *hovering && this.highlight != ix {
                    this.highlight = ix;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.activate(row, window, cx);
            }))
            .into_any_element()
    }
}

impl Render for QuickFix {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (icon, color, title) = match &self.target {
            Some(target) => {
                let color = match target.severity {
                    Severity::Error => t.red,
                    Severity::Warning => t.yellow,
                    _ => t.text_secondary,
                };
                (IconName::TriangleAlert, color, SharedString::from(crate::chrome::hover_card::problem_title(&target.message)))
            }
            None => (IconName::Lightbulb, t.yellow, SharedString::new_static("Code actions")),
        };
        let header = h_flex()
            .w_full()
            .flex_none()
            .h(px(26.))
            .pt(px(6.))
            .pb(px(5.))
            .px(px(9.))
            .gap(px(7.))
            .child(Icon::new(icon).flex_none().size(px(12.)).text_color(color))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(title),
            );
        let rows = self.rows();
        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len() + 1);
        for (ix, row) in rows.iter().enumerate() {
            if *row == Row::Ignore && ix > 0 {
                children.push(
                    div()
                        .flex_none()
                        .w_full()
                        .h(px(9.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .child(div().w_full().h(px(1.)).bg(t.veil(0x14)))
                        .into_any_element(),
                );
            }
            children.push(self.render_row(ix, *row, &t, cx));
        }
        if rows.is_empty() {
            children.push(
                div()
                    .h(px(26.))
                    .px(px(9.))
                    .flex()
                    .items_center()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child("No fixes here")
                    .into_any_element(),
            );
        }

        let fade = motion::duration(FADE_IN, cx);
        v_flex()
            .id("quick-fix")
            .key_context("DoveQuickFix")
            .track_focus(&self.focus_handle)
            .w(px(WIDTH))
            .p(px(5.))
            .gap(px(1.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| this.dismiss(true, cx)))
            .child(header)
            .children(children)
            .with_animation("quick-fix-in", Animation::new(fade), |popover, t| popover.opacity(t))
    }
}

/// The popover anchored where it belongs, above the pane's content.
pub fn overlay(quick_fix: &Entity<QuickFix>, cx: &App) -> impl IntoElement + use<> {
    let fixes = quick_fix.read(cx);
    floating::layer(&fixes.afloat, fixes.anchor(), quick_fix.clone())
}

/// A key chip.
pub(crate) fn kbd(t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .text_color(t.text_secondary)
}

/// "Editing gutter.rs" → "editing gutter.rs".
pub(crate) fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// How `language` silences the problem `code` from `source` on one line,
/// if it can: a Rust lint (not a compile error) takes `#[allow(...)]`
/// above it, TypeScript `// @ts-expect-error`, ESLint its disable comment,
/// Python `# noqa` or `# type: ignore`, clang-tidy `// NOLINTNEXTLINE`.
fn ignore_for(language: &str, source: &str, code: Option<&str>) -> Option<Ignore> {
    let code = code.filter(|code| !code.is_empty());
    match language {
        "rust" => {
            let code = code?;
            // E0599 and the like are errors; no attribute silences them.
            let error = code.len() == 5 && code.starts_with('E') && code[1..].chars().all(|c| c.is_ascii_digit());
            (!error).then(|| Ignore { text: format!("#[allow({code})]"), above: true, hint: "#[allow]" })
        }
        "typescript" | "tsx" | "javascript" | "jsx" => {
            if source.eq_ignore_ascii_case("eslint") {
                let rule = code.map(|code| format!(" {code}")).unwrap_or_default();
                Some(Ignore { text: format!("// eslint-disable-next-line{rule}"), above: true, hint: "eslint-disable" })
            } else {
                Some(Ignore { text: "// @ts-expect-error".into(), above: true, hint: "@ts-expect-error" })
            }
        }
        "python" => {
            if matches!(source.to_ascii_lowercase().as_str(), "pyright" | "mypy" | "pylance" | "basedpyright") {
                Some(Ignore { text: "# type: ignore".into(), above: false, hint: "# type: ignore" })
            } else {
                let rule = code.map(|code| format!(": {code}")).unwrap_or_default();
                Some(Ignore { text: format!("# noqa{rule}"), above: false, hint: "# noqa" })
            }
        }
        "c" | "cpp" => {
            let check = code.filter(|_| source.eq_ignore_ascii_case("clang-tidy"))?;
            Some(Ignore { text: format!("// NOLINTNEXTLINE({check})"), above: true, hint: "NOLINT" })
        }
        _ => None,
    }
}

/// `CONTEXT_LINES` around rows `first_row..=last_row` of `rope`, for the
/// agent: "\nLines 9-17 of `src/main.cpp`:\n\n```cpp\n…\n```\n".
pub(crate) fn code_lines(rope: &Rope, first_row: usize, last_row: usize, place: &str, language: &str) -> Part {
    let from = first_row.saturating_sub(CONTEXT_LINES);
    let to = (last_row + CONTEXT_LINES).min(rope.lines_len().saturating_sub(1));
    let lines = (from..=to).map(|row| rope.slice_line(row).to_string()).collect();
    Part::lines(place, from, lines, language)
}

/// The problem on the cursor's line nearest the cursor, errors first.
fn target_at(path: &Path, editor: &Entity<EditorState>, cx: &mut App) -> Option<Target> {
    let store = problems::store(cx);
    let store = store.read(cx);
    let file = store.file(path)?;
    let editor = editor.read(cx);
    let rope = editor.text();
    let cursor = editor.cursor_position();
    let line = cursor.line + 1;
    let col = cursor.character + 1;
    let rank = |severity: Severity| match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Note => 2,
        Severity::Help => 3,
    };
    let problem = file
        .problems
        .iter()
        .filter(|problem| problem.diagnostic.line == line)
        .min_by_key(|problem| {
            let diagnostic = &problem.diagnostic;
            let end = diagnostic.end.filter(|(end_line, _)| *end_line == line).map_or(u32::MAX, |(_, col)| col);
            let distance = if diagnostic.col == 0 || (diagnostic.col <= col && col <= end) {
                0
            } else {
                diagnostic.col.abs_diff(col)
            };
            (distance, rank(diagnostic.severity))
        })?;
    let diagnostic = &problem.diagnostic;
    let row = (line - 1) as usize;
    let line_start = rope.line_start_offset(row);
    let line_end = rope.line_end_offset(row);
    let start = if diagnostic.col == 0 {
        line_start
    } else {
        rope.position_to_offset(&Position::new(row as u32, diagnostic.col - 1))
    };
    let end = diagnostic
        .end
        .filter(|(end_line, _)| *end_line == line && diagnostic.col > 0)
        .map(|(_, col)| rope.position_to_offset(&Position::new(row as u32, col.saturating_sub(1))))
        .filter(|&end| end > start)
        .or_else(|| rope.word_range(start).map(|word| word.end).filter(|&end| end > start))
        .unwrap_or(line_end.max(start));
    Some(Target {
        range: start..end,
        line,
        col: diagnostic.col,
        message: problem.message.clone(),
        severity: diagnostic.severity,
        source: diagnostic.source,
        code: diagnostic.code.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::{Ignore, ignore_for, lower_first};

    #[test]
    fn a_rust_lint_is_allowed_above_the_line_but_an_error_is_not() {
        let lint = ignore_for("rust", "rustc", Some("unused_variables")).unwrap();
        assert_eq!(lint, Ignore { text: "#[allow(unused_variables)]".into(), above: true, hint: "#[allow]" });
        assert_eq!(ignore_for("rust", "clippy", Some("clippy::needless_return")).unwrap().text, "#[allow(clippy::needless_return)]");
        assert_eq!(ignore_for("rust", "rustc", Some("E0599")), None);
        assert_eq!(ignore_for("rust", "rust-analyzer", None), None);
    }

    #[test]
    fn each_language_silences_its_own_way() {
        assert_eq!(ignore_for("typescript", "eslint", Some("no-unused-vars")).unwrap().text, "// eslint-disable-next-line no-unused-vars");
        assert_eq!(ignore_for("typescript", "ts", Some("2304")).unwrap().text, "// @ts-expect-error");
        let python = ignore_for("python", "Ruff", Some("F401")).unwrap();
        assert_eq!((python.text.as_str(), python.above), ("# noqa: F401", false));
        assert_eq!(ignore_for("python", "Pyright", None).unwrap().text, "# type: ignore");
        assert_eq!(ignore_for("cpp", "clang-tidy", Some("bugprone-use-after-move")).unwrap().text, "// NOLINTNEXTLINE(bugprone-use-after-move)");
        assert_eq!(ignore_for("cpp", "clangd", Some("unused-includes")), None);
        assert_eq!(ignore_for("go", "gopls", Some("x")), None);
    }

    #[test]
    fn an_activity_reads_inside_a_sentence() {
        assert_eq!(lower_first("Editing gutter.rs"), "editing gutter.rs");
        assert_eq!(lower_first(""), "");
    }
}
