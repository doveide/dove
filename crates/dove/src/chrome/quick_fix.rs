//! The quick-fix popover: the glass menu under a squiggle with the
//! language server's fixes for it, and "Explain with the agent" last.
//!
//! Opened from a file pane (Ctrl+., the inline diagnostic pill, or Show
//! code actions). It reads the problem under the cursor from the problems
//! store, asks the file's server for code actions there, applies the one
//! picked, or starts the default agent on the problem with its code.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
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
    lsp::LspDocument,
    motion,
    panes::{
        agent::code_context::{self, Part},
        problems,
    },
    theme::{Tokens, tokens},
    workspace::Workspace,
};

const WIDTH: f32 = 400.;
const HEADER_HEIGHT: f32 = 28.;
const ROW_HEIGHT: f32 = 34.;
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
    pub workspace: WeakEntity<Workspace>,
}

pub enum QuickFixEvent {
    /// Closed; `refocus` when the editor should get focus back (not after
    /// an agent was started).
    Dismissed { refocus: bool },
}

pub struct QuickFix {
    focus_handle: FocusHandle,
    request: QuickFixRequest,
    target: Option<Target>,
    /// "clangd" in the header.
    source: SharedString,
    actions: Vec<lsp::CodeAction>,
    /// Over the actions, then the explain row.
    highlight: usize,
    /// Window coordinates of the popover's top left.
    anchor: Point<Pixels>,
    closed: bool,
    _fetch: Option<Task<()>>,
}

impl EventEmitter<QuickFixEvent> for QuickFix {}

impl Focusable for QuickFix {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl QuickFix {
    /// A popover for the problem under the editor's cursor (or the
    /// selection when there is none). It takes focus.
    pub fn new(request: QuickFixRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let target = target_at(&request.path, &request.editor, cx);
        let (rope, range, anchor) = {
            let editor = request.editor.read(cx);
            let rope = editor.text().clone();
            let range = target
                .as_ref()
                .map(|target| target.range.clone())
                .unwrap_or_else(|| editor.selected_range());
            // Off screen (scrolled away): the editor's top left.
            let bounds = editor
                .range_to_bounds(&range)
                .or_else(|| editor.range_to_bounds(&(range.start..range.start)))
                .unwrap_or_else(|| Bounds::new(editor.input_bounds().origin, size(px(0.), px(0.))));
            // The rows' text lines up just right of the squiggle's start.
            (rope, range, point(bounds.left() - px(10.), bounds.bottom() + px(4.)))
        };
        let server = request.doc.as_ref().and_then(|doc| doc.server_name(cx));
        let source = match (&target, server) {
            (Some(target), Some(server)) if target.source == "build" => server,
            (Some(target), _) => target.source,
            (None, Some(server)) => server,
            (None, None) => "dove",
        };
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
            source: SharedString::new_static(source),
            actions: Vec::new(),
            highlight: 0,
            anchor,
            closed: false,
            _fetch: fetch,
        }
    }

    pub fn anchor(&self) -> Point<Pixels> {
        self.anchor
    }

    fn rows(&self) -> usize {
        self.actions.len() + 1
    }

    fn dismiss(&mut self, refocus: bool, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.closed = true;
        cx.emit(QuickFixEvent::Dismissed { refocus });
    }

    fn activate(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        match self.actions.get(row).cloned() {
            Some(action) => self.apply(action, cx),
            None => self.explain(window, cx),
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

    /// Start the default agent on the problem and its code.
    fn explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.prompt(cx);
        let workspace = self.request.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
        });
        self.dismiss(false, cx);
    }

    fn prompt(&self, cx: &App) -> String {
        let editor = self.request.editor.read(cx);
        let rope = editor.text();
        let place = &self.request.place;
        let (first_row, last_row, intro) = match &self.target {
            Some(target) => {
                let row = target.line.saturating_sub(1) as usize;
                let at = if target.col > 0 {
                    format!("{place}:{}:{}", target.line, target.col)
                } else {
                    format!("{place}:{}", target.line)
                };
                let code = target.code.as_deref().map(|code| format!(" {code}")).unwrap_or_default();
                let intro = format!(
                    "Explain this {}{code} from {} at `{at}` and how to fix it:\n\n> {}\n",
                    target.severity.label(),
                    target.source,
                    target.message.replace('\n', "\n> "),
                );
                (row, row, intro)
            }
            None => {
                let start = rope.offset_to_point(editor.selected_range().start).row;
                let end = rope.offset_to_point(editor.selected_range().end).row;
                (start, end, format!("Explain this code from `{place}:{}`:\n", start + 1))
            }
        };
        code_context::text(&[Part::Text(intro), code_lines(rope, first_row, last_row, place, self.request.language)])
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows();
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(true, cx),
            "down" => {
                self.highlight = (self.highlight + 1) % rows;
                cx.notify();
            }
            "up" => {
                self.highlight = (self.highlight + rows - 1) % rows;
                cx.notify();
            }
            "enter" => self.activate(self.highlight, window, cx),
            "tab" => self.explain(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(
        &self,
        row: usize,
        icon: IconName,
        title: SharedString,
        key: Option<&'static str>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let highlighted = self.highlight == row;
        let fix = row < self.actions.len();
        let icon_color = if highlighted && fix { t.accent } else { t.text_secondary };
        h_flex()
            .id(("quick-fix-row", row))
            .w_full()
            .flex_none()
            .h(px(ROW_HEIGHT))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(highlighted, |this| this.bg(t.accent_tint))
            .child(Icon::new(icon).size(px(14.)).text_color(icon_color))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(title),
            )
            .child(div().flex_1())
            .when_some(key, |this, key| this.child(kbd(t).child(key)))
            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                if *hovering && this.highlight != row {
                    this.highlight = row;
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
        let header = h_flex()
            .w_full()
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .px(px(8.))
            .gap(px(7.))
            .child(Icon::new(IconName::Lightbulb).size(px(14.)).text_color(t.warning))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_muted)
                    .child("Quick fix"),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(t.line_number)
                    .child(self.source.clone()),
            );

        let explain_row = self.actions.len();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(self.rows());
        for (ix, action) in self.actions.iter().enumerate() {
            let key = (ix == self.highlight).then_some("↵");
            let title = SharedString::from(action.title.clone());
            rows.push(self.render_row(ix, IconName::WandSparkles, title, key, &t, cx));
        }
        rows.push(self.render_row(
            explain_row,
            IconName::Sparkles,
            SharedString::new_static("Explain with the agent"),
            Some("Tab"),
            &t,
            cx,
        ));

        let fade = motion::duration(FADE_IN, cx);
        v_flex()
            .id("quick-fix")
            .key_context("DoveQuickFix")
            .track_focus(&self.focus_handle)
            // The code under the popover is not under the pointer.
            .occlude()
            .w(px(WIDTH))
            .p(px(6.))
            .gap(px(1.))
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| this.dismiss(true, cx)))
            .child(header)
            .children(rows)
            .with_animation("quick-fix-in", Animation::new(fade), |popover, t| popover.opacity(t))
    }
}

/// The popover anchored where it belongs, above the pane's content.
pub fn overlay(quick_fix: &Entity<QuickFix>, cx: &App) -> impl IntoElement + use<> {
    deferred(
        anchored()
            .position(quick_fix.read(cx).anchor())
            .snap_to_window_with_margin(px(8.))
            .child(quick_fix.clone()),
    )
    .with_priority(1)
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
