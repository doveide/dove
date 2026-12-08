//! The references popover: every place the language server says a symbol
//! is used, as a card under it (the quick-fix menu's look). The
//! same list shows a symbol's implementations or type definitions when
//! there is more than one to go to.
//!
//! Opened from a file pane (Shift+F12 on the cursor's symbol, or the hover
//! card's References). Up and Down move, Enter or a click opens the place,
//! Escape or a click outside closes it.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{EditorState, RopeExt as _},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    chrome::floating::{self, Afloat},
    lsp::{LspDocument, Reference, ServerNow},
    motion,
    theme::{Tokens, tokens},
    workspace::Workspace,
};

const WIDTH: f32 = 460.;
const HEADER_HEIGHT: f32 = 28.;
const ROW_HEIGHT: f32 = 30.;
/// Rows shown before the list scrolls.
const VISIBLE_ROWS: usize = 10;
const FADE_IN: Duration = Duration::from_millis(120);

/// What a file pane hands the popover.
pub struct ReferencesRequest {
    pub editor: Entity<EditorState>,
    /// What the list is of, for its header: "References".
    pub title: &'static str,
    /// What it says with nothing in it: "No references found".
    pub empty: &'static str,
    /// The places, once the language server has answered.
    pub places: Task<anyhow::Result<Vec<Reference>>>,
    /// Byte offset of the symbol in the editor's text.
    pub offset: usize,
    /// The project folder, for showing paths relative to it.
    pub root: PathBuf,
    pub workspace: WeakEntity<Workspace>,
    /// The file's language server, to say when it is still indexing: its
    /// answer then misses places in the files it hasn't read yet.
    pub server: Option<Rc<LspDocument>>,
}

pub enum ReferencesEvent {
    /// Closed; `refocus` when the editor should get focus back.
    Dismissed { refocus: bool },
}

enum Load {
    Loading,
    Loaded(Vec<Reference>),
    Failed(SharedString),
}

pub struct ReferencesPopover {
    focus_handle: FocusHandle,
    title: &'static str,
    empty: &'static str,
    root: PathBuf,
    workspace: WeakEntity<Workspace>,
    /// The symbol, for the header.
    symbol: SharedString,
    load: Load,
    server: Option<Rc<LspDocument>>,
    /// Under the list: the server was still indexing when it answered.
    note: Option<SharedString>,
    highlight: usize,
    scroll: ScrollHandle,
    /// Window coordinates of the popover's top left.
    anchor: Point<Pixels>,
    closed: bool,
    _fetch: Task<()>,
    afloat: Afloat,
}

impl EventEmitter<ReferencesEvent> for ReferencesPopover {}

impl Focusable for ReferencesPopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ReferencesPopover {
    /// Asks the server and takes focus.
    pub fn new(request: ReferencesRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (word, anchor) = {
            let editor = request.editor.read(cx);
            let rope = editor.text();
            let word = rope.word_range(request.offset).unwrap_or(request.offset..request.offset);
            let bounds = editor
                .range_to_bounds(&word)
                .unwrap_or_else(|| Bounds::new(editor.input_bounds().origin, size(px(0.), px(0.))));
            let symbol = rope.slice(word.clone()).to_string();
            (symbol, point(bounds.left() - px(10.), bounds.bottom() + px(4.)))
        };
        let task = request.places;
        let fetch = cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.load = match result {
                    Ok(references) => Load::Loaded(references),
                    Err(err) => Load::Failed(crate::lsp::error_text(&err).into()),
                };
                this.note = this.server.as_ref().and_then(|server| server.server_now(cx)).as_ref().and_then(indexing_note).map(Into::into);
                this.highlight = 0;
                cx.notify();
            });
        });
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            focus_handle,
            title: request.title,
            empty: request.empty,
            root: request.root,
            workspace: request.workspace,
            symbol: word.into(),
            load: Load::Loading,
            server: request.server,
            note: None,
            highlight: 0,
            scroll: ScrollHandle::new(),
            anchor,
            closed: false,
            _fetch: fetch,
            afloat: floating::enter(floating::Kind::References, window, cx),
        }
    }

    pub fn anchor(&self) -> Point<Pixels> {
        self.anchor
    }

    fn references(&self) -> &[Reference] {
        match &self.load {
            Load::Loaded(references) => references,
            _ => &[],
        }
    }

    fn dismiss(&mut self, refocus: bool, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.closed = true;
        cx.emit(ReferencesEvent::Dismissed { refocus });
    }

    fn open(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reference) = self.references().get(ix).cloned() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.open_file_at(reference.path, reference.line, reference.col, window, cx)
            });
        });
        self.dismiss(false, cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.references().len();
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(true, cx),
            "down" if rows > 0 => {
                self.highlight = (self.highlight + 1) % rows;
                self.scroll.scroll_to_item(self.highlight);
                cx.notify();
            }
            "up" if rows > 0 => {
                self.highlight = (self.highlight + rows - 1) % rows;
                self.scroll.scroll_to_item(self.highlight);
                cx.notify();
            }
            "enter" => self.open(self.highlight, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// `src/render/queue.cpp`, relative to the project when inside it.
    fn place(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().into_owned())
    }

    fn render_row(&self, ix: usize, reference: &Reference, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let highlighted = self.highlight == ix;
        let file = reference
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder = self.place(reference.path.parent().unwrap_or(Path::new("")));
        h_flex()
            .id(("reference-row", ix))
            .w_full()
            .flex_none()
            .h(px(ROW_HEIGHT))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(highlighted, |this| this.bg(t.accent_tint))
            .child(
                h_flex()
                    .flex_none()
                    .w(px(150.))
                    .gap(px(4.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .child(format!("{file}:{}", reference.line)),
                    )
                    .child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_muted).child(folder)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child(reference.text.clone()),
            )
            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                if *hovering && this.highlight != ix {
                    this.highlight = ix;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.open(ix, window, cx);
            }))
            .into_any_element()
    }
}

impl Render for ReferencesPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = match &self.load {
            Load::Loading => SharedString::new_static("finding…"),
            Load::Loaded(references) if references.len() == 1 => SharedString::new_static("1 place"),
            Load::Loaded(references) => format!("{} places", references.len()).into(),
            Load::Failed(_) => SharedString::new_static("failed"),
        };
        let header = h_flex()
            .w_full()
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .px(px(8.))
            .gap(px(7.))
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_secondary))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_muted)
                    .child(self.title),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child(self.symbol.clone()),
            )
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.)).text_color(t.line_number).child(count));

        let body = match &self.load {
            Load::Loaded(references) if !references.is_empty() => {
                let rows: Vec<AnyElement> = references
                    .iter()
                    .enumerate()
                    .map(|(ix, reference)| self.render_row(ix, reference, &t, cx))
                    .collect();
                div()
                    .id("references-list")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .max_h(px(ROW_HEIGHT * VISIBLE_ROWS as f32 + 2.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows)
                    .into_any_element()
            }
            Load::Loaded(_) => message(self.empty, &t),
            Load::Loading => message("Asking the language server…", &t),
            Load::Failed(err) => message(err.clone(), &t),
        };

        let fade = motion::duration(FADE_IN, cx);
        v_flex()
            .id("references")
            .key_context("DoveReferences")
            .track_focus(&self.focus_handle)
            .w(px(WIDTH))
            .p(px(6.))
            .gap(px(1.))
            .rounded(t.radius_popover)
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
            .child(body)
            .when_some(self.note.clone(), |popover, note| {
                popover.child(
                    div()
                        .w_full()
                        .px(px(10.))
                        .py(px(6.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(note),
                )
            })
            .with_animation("references-in", Animation::new(fade), |popover, t| popover.opacity(t))
    }
}

fn message(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div()
        .h(px(ROW_HEIGHT))
        .px(px(10.))
        .flex()
        .items_center()
        .text_size(px(12.5))
        .text_color(t.text_muted)
        .child(text.into())
        .into_any_element()
}

/// What the popover says under the list while `server` still reads the
/// project ("clangd is still indexing (40/117 34%)…"), else nothing.
fn indexing_note(server: &ServerNow) -> Option<String> {
    if server.loading {
        return Some(format!("{} is still loading the project: places may be missing", server.name));
    }
    let work = server.work.iter().find(|work| work.to_lowercase().contains("index"))?;
    // "indexing: 40/117 34%" (title, message, percentage) or "indexing 34%".
    let detail = work.split_once(": ").or_else(|| work.split_once(' ')).map(|(_, detail)| detail.trim());
    Some(match detail.filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("{} is still indexing ({detail}): places may be missing", server.name),
        None => format!("{} is still indexing: places may be missing", server.name),
    })
}

/// The popover anchored where it belongs, above the pane's content.
pub fn overlay(popover: &Entity<ReferencesPopover>, cx: &App) -> impl IntoElement + use<> {
    let list = popover.read(cx);
    floating::layer(&list.afloat, list.anchor(), popover.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::ServerStatus;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use std::prelude::rust_2024::test;

    fn server(work: &[&str], loading: bool) -> ServerNow {
        ServerNow { name: "clangd", status: ServerStatus::Running, work: work.iter().map(|work| (*work).to_owned()).collect(), loading }
    }

    #[test]
    fn the_note_says_how_far_indexing_got() {
        assert_eq!(
            indexing_note(&server(&["indexing: 40/117 34%"], false)).as_deref(),
            Some("clangd is still indexing (40/117 34%): places may be missing")
        );
        assert_eq!(indexing_note(&server(&["Indexing"], false)).as_deref(), Some("clangd is still indexing: places may be missing"));
        assert_eq!(
            indexing_note(&server(&[], true)).as_deref(),
            Some("clangd is still loading the project: places may be missing")
        );
    }

    #[test]
    fn other_work_makes_no_note() {
        assert_eq!(indexing_note(&server(&[], false)), None);
        assert_eq!(indexing_note(&server(&["cargo check 50%"], false)), None);
    }
}
