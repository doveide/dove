//! A file pane: the code editor with git gutter marks, for markdown a
//! Rendered/Source toggle, and for a picture the image view (an SVG with an
//! Image/Source toggle).

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use dove_git::{Hunk, HunkKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelId, PanelState},
    h_flex,
    input::{
        self, Editor, EditorState, GutterDecoration, GutterDecorationCollection, InputEvent, OverviewRulerDecoration,
        OverviewRulerDecorationCollection, OverviewRulerLane, RopeExt as _, TabSize,
    },
    native_menu::NativeMenu,
    text::{TextView, TextViewState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{
        AskAgentAboutSelection, CloseFile, CopyPath, CopyRelativePath, FILE_CONTEXT, FindReferences, FormatDocument,
        GoToImplementation, GoToTypeDefinition, OpenMarkdownPreview, OpenTerminalHere, QuickFix, RenameSymbol,
        RevealInFiles, SaveFile, ShowDisassembly, SplitRight, ToggleMarkdownMode,
    },
    chrome::{
        confirm::Confirm,
        hover_card::{HoverCard, HoverCardEvent, HoverCardRequest},
        server_bar,
        quick_fix::{self, QuickFix as QuickFixPopover, QuickFixEvent, QuickFixRequest},
        references::{self, ReferencesEvent, ReferencesPopover, ReferencesRequest},
        rename::{self, RenameEvent, RenamePopover, RenameRequest},
        signature_help::SignatureHelp,
    },
    lsp::{self, Goto, LspDocument, Reference, RenameTarget},
    panes::{
        FileState, PaneDeps, SELECT_EASE, Tool, Tools, build, ease, ease_id, file_icon, language_for, language_label,
        mix, panel_state,
        agent::code_context::{self, Excerpt, Part},
        image_view::{self, ImageView, Kind as ImageKind},
        problems::{self, EditorProblems},
        debug::{self as debugger, editor::EditorDebug},
    },
    project::{NoticeLevel, Project, ProjectEvent},
    settings::Settings,
    theme::tokens,
    workspace::notify,
};

pub const PANEL_NAME: &str = "dove.file";

/// Files larger than this are not opened.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Delay between an edit and recomputing the git gutter.
const GUTTER_DEBOUNCE: Duration = Duration::from_millis(150);
/// How long a save waits for the language server to format the file
/// before it saves it as it is.
const FORMAT_ON_SAVE_WAIT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::Crlf => "CRLF",
        }
    }
}

pub struct FilePanel {
    deps: PaneDeps,
    path: PathBuf,
    /// The file name, shown in the tab.
    name: SharedString,
    /// Folder name, then the path's components, for the breadcrumb.
    crumbs: Vec<SharedString>,
    editor: Entity<EditorState>,
    rendered_view: Option<Entity<TextViewState>>,
    rendered: bool,
    focus_handle: FocusHandle,
    /// The text as last loaded or saved, with `\n` line endings.
    saved: String,
    dirty: bool,
    line_ending: LineEnding,
    /// "C++ · Spaces: 4 · UTF-8 · LF", the language server pill's tooltip.
    details: SharedString,
    /// The language server's status for the header pill ("clangd 19");
    /// `None` hides the pill (no server for the file).
    lsp_status: Option<SharedString>,
    /// The file's language server, when one covers its language.
    lsp: Option<Rc<LspDocument>>,
    /// Whether the file's server is missing (the install bar shows).
    lsp_missing: bool,
    /// The open quick-fix popover.
    quick_fix: Option<(Entity<QuickFixPopover>, Subscription)>,
    /// The card for what is under the pointer: problem, hover, value.
    hover_card: Entity<HoverCard>,
    /// The open references popover.
    references: Option<(Entity<ReferencesPopover>, Subscription)>,
    /// The open rename popover.
    rename: Option<(Entity<RenamePopover>, Subscription)>,
    /// The signature of the call being typed, above the cursor.
    signature_help: Entity<SignatureHelp>,
    /// The language server answering a rename's preparation, a go to or a
    /// format; the next one asked replaces it.
    lsp_request: Task<()>,
    /// Formatting before a save (Settings › Toolchains › Format on save).
    saving: Task<()>,
    load_error: Option<SharedString>,
    /// The image view, for a picture (by its name, or by its first bytes
    /// when the name says nothing); shown while `rendered`.
    image: Option<Entity<ImageView>>,
    hunks: Vec<Hunk>,
    /// "N vs index" for the header chip, rebuilt when the hunk count changes.
    diff_label: SharedString,
    tracked: bool,
    gutter: GutterDecorationCollection,
    ruler: OverviewRulerDecorationCollection,
    /// The file's build problems: squiggles and scrollbar marks.
    problems: EditorProblems,
    /// Breakpoints, the execution line and inline values (the debugger).
    debug: EditorDebug,
    diff_task: Option<Task<()>>,
    tools: Tools,
    _subscriptions: Vec<Subscription>,
}

impl FilePanel {
    pub fn new(
        deps: PaneDeps,
        path: PathBuf,
        rendered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = language_for(&path);
        // A picture opens in the image view, not read as text here; an SVG
        // is text too, for its Source mode.
        let named_image = ImageKind::by_name(&path);
        let (text, line_ending, load_error) = match named_image {
            Some(kind) if !kind.is_svg() => (String::new(), LineEnding::Lf, Some(SharedString::new_static("An image"))),
            _ => match read_text(&path) {
                Ok((text, line_ending)) => (text, line_ending, None),
                Err(err) => (String::new(), LineEnding::Lf, Some(err)),
            },
        };
        // A binary file whose name says nothing may still be a picture.
        let image_kind = named_image.or_else(|| load_error.as_ref().and_then(|_| image_view::sniff_file(&path)));
        let image = image_kind.map(|kind| cx.new(|cx| ImageView::new(path.clone(), kind, &deps.project, cx)));
        let line_number_size = tokens(cx).line_number_size;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .line_number_text_size(line_number_size)
                .indent_guides(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .soft_wrap(false)
                .default_value(text.clone())
        });
        let (gutter, ruler) = editor.update(cx, |editor, cx| {
            (
                editor.create_gutter_decorations_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            )
        });
        let problem_store = problems::store(cx);
        let problems = EditorProblems::new(&editor, cx);
        let debug_store = debugger::store(cx);
        let debug = EditorDebug::new(&path, &editor, cx.weak_entity().into(), cx);
        let is_markdown = language == "markdown";
        let rendered_view = is_markdown.then(|| cx.new(|cx| TextViewState::markdown(&text, cx)));
        let root = deps.project.read(cx).root().to_path_buf();
        let lsp = match load_error {
            // No local language server for a file on an SSH host.
            None if crate::remote::fs::is_ssh_path(&path) => None,
            None => lsp::attach(&editor, &path, &root, deps.workspace.clone(), window, cx).map(Rc::new),
            Some(_) => None,
        };
        // The inline diagnostic pill opens the quick fix for its problem.
        let open_quick_fix: Rc<dyn Fn(usize, &mut Window, &mut App)> =
            Rc::new(|_, window, cx| window.dispatch_action(Box::new(QuickFix), cx));
        editor.update(cx, |editor, _| editor.set_line_annotation_click(Some(open_quick_fix)));
        let hover_card = cx.new(|cx| {
            let place = deps
                .project
                .read(cx)
                .relative(&path)
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            HoverCard::new(
                HoverCardRequest {
                    editor: editor.clone(),
                    place,
                    language,
                    doc: lsp.clone(),
                    workspace: deps.workspace.clone(),
                },
                window,
                cx,
            )
        });
        let signature_help = cx.new(|cx| SignatureHelp::new(editor.clone(), lsp.clone(), window, cx));

        let mut subscriptions = vec![
            cx.subscribe_in(&hover_card, window, |this, _, event: &HoverCardEvent, window, cx| {
                // The others are a placed card's, which a file pane's is not.
                if let HoverCardEvent::FindReferences(offset) = event {
                    this.open_references(*offset, window, cx);
                }
            }),
            cx.subscribe_in(&editor, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.on_edit(cx);
                }
            }),
            cx.observe(&editor, |_, _, cx| cx.notify()),
            cx.subscribe(&deps.project, |this, project, event: &ProjectEvent, cx| {
                if matches!(event, ProjectEvent::GitChanged | ProjectEvent::RootChanged) {
                    this.schedule_diff(Duration::ZERO, cx);
                }
                if matches!(event, ProjectEvent::RootChanged) {
                    this.crumbs = crumbs_for(project.read(cx), &this.path);
                    cx.notify();
                }
            }),
            cx.observe(&problem_store, |this, _, cx| this.problems.sync(&this.path, &this.editor, cx)),
            cx.observe(&debug_store, |this, _, cx| {
                if this.debug.sync(&this.path, &this.editor, cx) {
                    cx.notify();
                }
            }),
        ];
        if lsp.is_some() {
            subscriptions.extend(Self::observe_lsp(cx));
        }
        let name: SharedString = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into();
        let crumbs = crumbs_for(deps.project.read(cx), &path);
        let details = format!(
            "{} · {INDENT} · UTF-8 · {}",
            language_label(language),
            line_ending.label()
        )
        .into();
        let weak = cx.weak_entity();
        let tools: Tools = Rc::new([Tool {
            id: "file-split",
            icon: IconName::Columns2,
            label: "Split right",
            run: Box::new(move |window, cx| {
                // Split this pane, not whichever one has focus.
                let _ = weak.update(cx, |this, cx| this.focus_handle(cx).focus(window, cx));
                window.dispatch_action(Box::new(SplitRight), cx);
            }),
        }]);

        let mut this = Self {
            deps,
            path,
            name,
            crumbs,
            editor,
            rendered_view,
            rendered: (rendered && is_markdown) || image.is_some(),
            focus_handle: cx.focus_handle(),
            saved: text,
            dirty: false,
            line_ending,
            details,
            rename: None,
            signature_help,
            lsp_request: Task::ready(()),
            saving: Task::ready(()),
            lsp_status: None,
            lsp,
            lsp_missing: false,
            quick_fix: None,
            hover_card,
            references: None,
            load_error,
            image,
            hunks: Vec::new(),
            diff_label: SharedString::default(),
            tracked: false,
            gutter,
            ruler,
            problems,
            debug,
            diff_task: None,
            tools,
            _subscriptions: subscriptions,
        };
        this.schedule_diff(Duration::ZERO, cx);
        this.problems.sync(&this.path, &this.editor, cx);
        this.debug.sync(&this.path, &this.editor, cx);
        this.lsp_status = this.lsp.as_ref().and_then(|lsp| lsp.status_label(cx));
        this.lsp_missing = this.lsp.as_ref().is_some_and(|lsp| lsp.missing(cx).is_some());
        let id = cx.entity_id();
        cx.on_release(move |_, _| server_bar::forget(id)).detach();
        this
    }

    /// Split right, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    /// Follow the language server: its status pill, and the install bar
    /// while it is missing (with the install's progress).
    fn observe_lsp(cx: &mut Context<Self>) -> [Subscription; 2] {
        let lsp_store = lsp::store(cx);
        let installs = lsp::installs::installs(cx);
        [
            cx.observe(&lsp_store, |this, _, cx| {
                let status = this.lsp.as_ref().and_then(|lsp| lsp.status_label(cx));
                this.set_lsp_status(status, cx);
                let missing = this.lsp.as_ref().is_some_and(|lsp| lsp.missing(cx).is_some());
                if missing != this.lsp_missing {
                    this.lsp_missing = missing;
                    cx.notify();
                }
            }),
            cx.observe(&installs, |this, _, cx| {
                if this.lsp_missing {
                    cx.notify();
                }
            }),
        ]
    }

    /// The language server's status for the header pill ("clangd 19"), or
    /// `None` to hide it.
    pub(crate) fn set_lsp_status(&mut self, status: Option<SharedString>, cx: &mut Context<Self>) {
        if self.lsp_status != status {
            self.lsp_status = status;
            cx.notify();
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Show the file at `path` from now on: the files block renamed it (or a
    /// folder above it). The tab, the buffer with its unsaved edits, the
    /// cursor and the undo history stay; saving writes to `path`. The
    /// language follows the new name, and the language server hears of the
    /// move as the old file closing and the new one opening.
    pub(crate) fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path == path {
            return;
        }
        // The store observer is there when the pane opened with a server.
        let had_lsp = self.lsp.is_some();
        if let Some(lsp) = self.lsp.take() {
            lsp.detach(&self.editor, cx);
        }
        self.path = path;
        self.name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into();
        self.crumbs = crumbs_for(self.deps.project.read(cx), &self.path);
        let language = language_for(&self.path);
        self.editor.update(cx, |editor, cx| editor.set_highlighter(language, cx));
        self.details = format!(
            "{} · {INDENT} · UTF-8 · {}",
            language_label(language),
            self.line_ending.label()
        )
        .into();
        // A markdown file keeps its rendered view; another loses it.
        if language == "markdown" {
            if self.rendered_view.is_none() {
                let text = self.editor.read(cx).text().to_string();
                self.rendered_view = Some(cx.new(|cx| TextViewState::markdown(&text, cx)));
            }
        } else if self.rendered_view.take().is_some() && self.rendered {
            self.rendered = false;
            self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        // A picture keeps showing, read from its new name.
        if let Some(image) = &self.image {
            let path = self.path.clone();
            image.update(cx, |image, cx| image.set_path(path, cx));
        }
        let root = self.deps.project.read(cx).root().to_path_buf();
        self.lsp = match self.load_error {
            None if crate::remote::fs::is_ssh_path(&self.path) => None,
            None => lsp::attach(&self.editor, &self.path, &root, self.deps.workspace.clone(), window, cx).map(Rc::new),
            Some(_) => None,
        };
        let doc = self.lsp.clone();
        self.signature_help.update(cx, |help, cx| help.set_doc(doc, cx));
        if self.lsp.is_some() && !had_lsp {
            let subscriptions = Self::observe_lsp(cx);
            self._subscriptions.extend(subscriptions);
        }
        self.lsp_status = self.lsp.as_ref().and_then(|lsp| lsp.status_label(cx));
        self.lsp_missing = self.lsp.as_ref().is_some_and(|lsp| lsp.missing(cx).is_some());
        // Breakpoints and problems are kept by path.
        self.debug = EditorDebug::new(&self.path, &self.editor, cx.weak_entity().into(), cx);
        self.debug.sync(&self.path, &self.editor, cx);
        self.problems.sync(&self.path, &self.editor, cx);
        self.schedule_diff(Duration::ZERO, cx);
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
    }

    /// The code editor (the disassembly puts its source bands in it).
    pub(crate) fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    pub(crate) fn workspace(&self) -> WeakEntity<crate::workspace::Workspace> {
        self.deps.workspace.clone()
    }

    pub fn is_markdown(&self) -> bool {
        self.rendered_view.is_some()
    }

    /// Whether this is an SVG, shown as an image or as its source.
    fn is_svg(&self) -> bool {
        self.image.is_some() && self.load_error.is_none()
    }

    /// Whether the buffer has changes not yet saved.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Read the file again (the debugger wrote a frame's disassembly to it
    /// anew), unless the buffer has changes of its own.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            return;
        }
        let Ok((text, line_ending)) = read_text(&self.path) else { return };
        if text == self.saved && self.load_error.is_none() {
            return;
        }
        self.line_ending = line_ending;
        self.load_error = None;
        self.saved = text.clone();
        self.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
        cx.notify();
    }

    /// The cursor's 1-based line and column.
    pub fn cursor(&self, cx: &App) -> (u32, u32) {
        let position = self.editor.read(cx).cursor_position();
        (position.line + 1, position.character + 1)
    }

    /// Put the cursor on 1-based `line`:`col` (0: unknown) and scroll it
    /// into view, showing the source of a rendered markdown file.
    pub fn goto(&mut self, line: u32, col: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() {
            return;
        }
        self.set_rendered(false, window, cx);
        let position = input::Position::new(line.saturating_sub(1), col.saturating_sub(1));
        self.editor
            .update(cx, |editor, cx| editor.set_cursor_position(position, window, cx));
        // A pane opened just now has not been laid out, so the editor could
        // not scroll yet: move again once it has drawn.
        let editor = self.editor.clone();
        window.on_next_frame(move |window, cx| {
            editor.update(cx, |editor, cx| editor.set_cursor_position(position, window, cx));
        });
    }

    fn file_name(&self) -> SharedString {
        self.name.clone()
    }

    fn on_edit(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().to_string();
        let dirty = text != self.saved;
        if dirty != self.dirty {
            self.dirty = dirty;
            cx.emit(PanelEvent::LayoutChanged);
        }
        if self.rendered
            && let Some(view) = &self.rendered_view
        {
            view.update(cx, |view, cx| view.set_text(&text, cx));
        }
        self.schedule_diff(GUTTER_DEBOUNCE, cx);
        self.debug.edited(&self.path, &self.editor, cx);
        cx.notify();
    }

    /// Recompute the gutter against the git index after `delay`.
    fn schedule_diff(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let project = self.deps.project.read(cx);
        let (Some(root), Some(relative)) = (
            project.git_root().map(Path::to_path_buf),
            project.git_relative(&self.path),
        ) else {
            self.set_hunks(Vec::new(), false, cx);
            return;
        };
        let text = self.editor.read(cx).text().to_string();
        self.diff_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let result = cx
                .background_executor()
                .spawn(async move { dove_git::diff_against_index(&root, &relative, &text) })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Some(hunks)) => this.set_hunks(hunks, true, cx),
                Ok(None) => this.set_hunks(Vec::new(), false, cx),
                Err(err) => {
                    log::warn!("git diff failed: {err:#}");
                    this.set_hunks(Vec::new(), false, cx);
                }
            });
        }));
    }

    fn set_hunks(&mut self, hunks: Vec<Hunk>, tracked: bool, cx: &mut Context<Self>) {
        self.tracked = tracked;
        let t = tokens(cx);
        let rope = self.editor.read(cx).text().clone();
        let lines = rope.lines_len().max(1);
        let total = rope.len();
        let mut marks = Vec::with_capacity(hunks.len());
        let mut ruler = Vec::with_capacity(hunks.len());
        for hunk in &hunks {
            let (range, color) = match hunk.kind {
                HunkKind::Added | HunkKind::Modified => {
                    let first = hunk.start.min(lines - 1);
                    let last = (hunk.start + hunk.lines.max(1) - 1).min(lines - 1);
                    let start = rope.line_start_offset(first);
                    let mut end = rope.line_end_offset(last);
                    if end == start {
                        // An empty line still needs a non-empty range to mark it.
                        end = (end + 1).min(total);
                    }
                    let color = if hunk.kind == HunkKind::Added {
                        t.git_added
                    } else {
                        t.git_modified
                    };
                    (start..end, color)
                }
                HunkKind::Deleted => {
                    let offset = if hunk.start >= lines {
                        total
                    } else {
                        rope.line_start_offset(hunk.start)
                    };
                    (offset..offset, t.git_deleted)
                }
            };
            marks.push(GutterDecoration::new(range.clone()).with_color(color));
            ruler.push(
                OverviewRulerDecoration::new(range)
                    .with_lane(OverviewRulerLane::Left)
                    .with_color(color),
            );
        }
        self.gutter.set(marks, cx);
        self.ruler.set(ruler, cx);
        if self.hunks != hunks {
            if self.hunks.len() != hunks.len() {
                self.diff_label = format!("{} vs index", hunks.len()).into();
            }
            self.hunks = hunks;
            cx.notify();
        }
    }

    /// Save the file: write the buffer to disk, formatted first by its
    /// language server when Settings says so (and the server formats).
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_then(false, window, cx);
    }

    /// [`Self::save`], and with `close` remove the pane once the file is
    /// written.
    fn save_then(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() {
            return;
        }
        let formatter = self
            .lsp
            .clone()
            .filter(|lsp| lsp.has_formatting(cx) && Settings::load().format_on_save);
        let Some(formatter) = formatter else {
            self.write(window, cx);
            if close && !self.dirty {
                self.remove(window, cx);
            }
            return;
        };
        let format = formatter.format(cx);
        let late = cx.background_executor().timer(FORMAT_ON_SAVE_WAIT);
        self.saving = cx.spawn_in(window, async move |this, cx| {
            let formatted = smol::future::or(format, async {
                late.await;
                Err(anyhow::anyhow!("the language server took too long"))
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The file is saved either way, as it is.
                if let Err(err) = formatted {
                    let text = format!("Saved {} without formatting: {}", this.name, lsp::error_text(&err));
                    notify(window, cx, NoticeLevel::Error, text);
                }
                this.write(window, cx);
                if close && !this.dirty {
                    this.remove(window, cx);
                }
            });
        });
    }

    /// Write the buffer to disk.
    fn write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().to_string();
        let on_disk = match self.line_ending {
            LineEnding::Lf => text.clone(),
            LineEnding::Crlf => text.replace('\n', "\r\n"),
        };
        // Files on SSH hosts are written over SFTP.
        let written = crate::remote::fs::write(&self.path, on_disk.as_bytes())
            .unwrap_or_else(|| std::fs::write(&self.path, &on_disk));
        match written {
            Ok(()) => {
                self.saved = text;
                self.dirty = false;
                if let Some(image) = &self.image {
                    image.update(cx, |image, cx| image.show_source(None, cx));
                }
                self.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                self.schedule_diff(Duration::ZERO, cx);
                let root = self.deps.project.read(cx).root().to_path_buf();
                build::file_saved(root, cx);
                super::tests::file_saved(&self.path, cx);
                crate::flow_triggers::file_saved(&self.path, cx);
                if let Some(lsp) = &self.lsp {
                    lsp.saved(cx);
                }
                cx.emit(PanelEvent::LayoutChanged);
                cx.notify();
            }
            Err(err) => notify(
                window,
                cx,
                NoticeLevel::Error,
                format!("Could not save {}: {err}", self.path.display()),
            ),
        }
    }

    fn set_rendered(&mut self, rendered: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !(self.is_markdown() || self.is_svg()) || self.rendered == rendered {
            return;
        }
        self.rendered = rendered;
        if rendered {
            let text = self.editor.read(cx).text().to_string();
            if let Some(view) = &self.rendered_view {
                view.update(cx, |view, cx| view.set_text(&text, cx));
            }
            // An SVG edited and not saved shows what was typed.
            if let Some(image) = &self.image {
                let source = self.dirty.then(|| text.into_bytes());
                image.update(cx, |image, cx| image.show_source(source, cx));
            }
            self.focus_handle(cx).focus(window, cx);
        } else {
            self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
    }

    /// Show the rendered markdown view.
    pub fn show_rendered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_rendered(true, window, cx);
    }

    /// Close the pane the way every pane closes ([`Workspace::close_panel`]),
    /// which asks first when there are unsaved changes.
    ///
    /// [`Workspace::close_panel`]: crate::workspace::Workspace::close_panel
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = PanelId::from(cx.entity_id());
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.close_panel(panel, window, cx));
        });
    }

    /// Whether the pane may close now: yes without unsaved changes, else it
    /// asks to save and closes itself once they are saved or discarded.
    fn ask_to_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.dirty {
            return true;
        }
        let this = cx.entity();
        let answer = Confirm::new(format!("Save changes to {}?", self.file_name()))
            .detail("Your changes will be lost if you don't save them.")
            .choice("Save")
            .danger("Don't Save")
            .cancel("Cancel")
            // Saving loses nothing: Enter saves.
            .default_choice(0)
            .ask(window, cx);
        window
            .spawn(cx, async move |cx| {
                let Some(answer) = answer.await else {
                    return;
                };
                let _ = this.update_in(cx, |this, window, cx| match answer {
                    0 => this.save_then(true, window, cx),
                    1 => this.remove(window, cx),
                    _ => {}
                });
            })
            .detach();
        false
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.remove_panel(this, window, cx));
        });
    }

    /// The editor's right-click menu: editing, the file's path and place,
    /// and asking the default agent. Go to definition and Show code actions
    /// are listed only when a language server provides them.
    fn context_menu(&self, menu: NativeMenu, cx: &App) -> NativeMenu {
        let capabilities = self.editor.read(cx).context_menu_capabilities();
        let enabled = !capabilities.is_disabled();
        let editable = capabilities.is_editable();
        let copyable = capabilities.is_copyable();
        let mut menu = menu;
        if capabilities.has_definition() {
            menu = menu.menu_with_icon_disabled(
                "Go to definition",
                IconName::SquareFunction,
                !enabled,
                Box::new(input::GoToDefinition),
            );
        }
        if let Some(lsp) = &self.lsp {
            if lsp.has_goto(Goto::TypeDefinition, cx) {
                menu = menu.menu_with_icon_disabled(
                    "Go to type definition",
                    IconName::Shapes,
                    !enabled,
                    Box::new(GoToTypeDefinition),
                );
            }
            if lsp.has_goto(Goto::Implementation, cx) {
                menu = menu.menu_with_icon_disabled(
                    "Go to implementation",
                    IconName::Shapes,
                    !enabled,
                    Box::new(GoToImplementation),
                );
            }
        }
        if capabilities.has_code_actions() {
            menu = menu.menu_with_icon_disabled(
                "Show code actions",
                IconName::Lightbulb,
                !editable,
                Box::new(QuickFix),
            );
        }
        if let Some(lsp) = &self.lsp {
            if lsp.has_rename(cx) {
                menu = menu.menu_with_icon_disabled(
                    "Rename symbol",
                    IconName::PencilLine,
                    !editable,
                    Box::new(RenameSymbol),
                );
            }
            if lsp.has_formatting(cx) {
                menu = menu.menu_with_icon_disabled(
                    "Format document",
                    IconName::WandSparkles,
                    !editable,
                    Box::new(FormatDocument),
                );
            }
        }
        if !menu.is_empty() {
            menu = menu.separator();
        }
        menu = menu
            .menu_with_icon_disabled("Cut", IconName::Scissors, !(editable && copyable), Box::new(input::Cut))
            .menu_with_icon_disabled("Copy", IconName::Copy, !copyable, Box::new(input::Copy))
            .menu_with_icon_disabled("Paste", IconName::ClipboardPaste, !editable, Box::new(input::Paste))
            .menu_with_icon("Select all", IconName::SquareDashedText, Box::new(input::SelectAll))
            .separator()
            .menu_with_icon("Copy path", IconName::Link, Box::new(CopyPath));
        if self.deps.project.read(cx).relative(&self.path).is_some() {
            menu = menu.menu_with_icon("Copy relative path", IconName::Link2, Box::new(CopyRelativePath));
        }
        menu.menu_with_icon("Reveal in Files", IconName::FolderSearch, Box::new(RevealInFiles))
            .menu_with_icon("Open in terminal here", IconName::SquareTerminal, Box::new(OpenTerminalHere))
            .menu_with_icon("Show disassembly", IconName::Binary, Box::new(ShowDisassembly))
            .separator()
            .menu_with_icon_disabled(
                "Ask agent about selection",
                IconName::BotMessageSquare,
                !capabilities.has_selection(),
                Box::new(AskAgentAboutSelection),
            )
    }

    /// Put the file's path on the clipboard: absolute, or relative to the
    /// project folder.
    fn copy_path(&mut self, relative: bool, cx: &mut Context<Self>) {
        let text = if relative {
            match self.deps.project.read(cx).relative(&self.path) {
                Some(relative) => relative,
                None => return,
            }
        } else {
            self.path.to_string_lossy().into_owned()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Select the file in the files block, docking it if needed.
    fn reveal_in_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let workspace = self.deps.workspace.clone();
        // After this pane's update: the workspace reads its panes.
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.pin_files(&path, window, cx));
        });
    }

    /// A terminal in the file's folder.
    fn open_terminal_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.path.parent().map(Path::to_path_buf) else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.new_terminal_in(dir, window, cx));
        });
    }

    /// Start the default agent on the selection, as the flight sheet's Ask
    /// row does, with the file and lines it came from.
    fn ask_agent_about_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let range = editor.selected_range();
        if range.is_empty() {
            return;
        }
        let rope = editor.text();
        let first = rope.offset_to_point(range.start).row + 1;
        let end = rope.offset_to_point(range.end);
        // A selection of whole lines ends at the start of the next one.
        let last = if end.column == 0 && end.row + 1 > first {
            end.row
        } else {
            end.row + 1
        };
        let text = editor.selected_text().to_string();
        let place = self
            .deps
            .project
            .read(cx)
            .relative(&self.path)
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let lines = if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        };
        let language = language_for(&self.path);
        let prompt = code_context::text(&[
            Part::Text(format!("Explain this code from `{place}:{lines}`:\n\n")),
            Part::Lines(Excerpt {
                path: place,
                first,
                last,
                language: language.to_owned(),
                code: text.trim_end_matches('\n').to_owned(),
                marked: None,
                labelled: false,
            }),
        ]);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
        });
    }

    /// The quick-fix popover for the problem under the cursor: the language
    /// server's fixes, and asking the agent about it.
    pub fn open_quick_fix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered {
            return;
        }
        let request = QuickFixRequest {
            editor: self.editor.clone(),
            path: self.path.clone(),
            place: self
                .deps
                .project
                .read(cx)
                .relative(&self.path)
                .unwrap_or_else(|| self.path.to_string_lossy().into_owned()),
            language: language_for(&self.path),
            doc: self.lsp.clone(),
            workspace: self.deps.workspace.clone(),
        };
        let popover = cx.new(|cx| QuickFixPopover::new(request, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &QuickFixEvent, window, cx| {
            let QuickFixEvent::Dismissed { refocus } = event;
            this.quick_fix = None;
            if *refocus {
                this.editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
            this.popovers_changed(cx);
        });
        self.quick_fix = Some((popover, subscription));
        self.popovers_changed(cx);
    }

    /// The references popover for the symbol at byte `offset`.
    pub fn open_references(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered {
            return;
        }
        let Some(doc) = self.lsp.clone() else {
            return;
        };
        let rope = self.editor.read(cx).text().clone();
        let places = doc.references(&rope, offset, cx);
        self.open_places("References", "No references found", places, offset, window, cx);
    }

    /// The references popover's list of `places` the symbol at byte
    /// `offset` leads to, under `title`.
    fn open_places(
        &mut self,
        title: &'static str,
        empty: &'static str,
        places: Task<anyhow::Result<Vec<Reference>>>,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = ReferencesRequest {
            editor: self.editor.clone(),
            title,
            empty,
            places,
            offset,
            root: self.deps.project.read(cx).root().to_path_buf(),
            workspace: self.deps.workspace.clone(),
        };
        let popover = cx.new(|cx| ReferencesPopover::new(request, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &ReferencesEvent, window, cx| {
            let ReferencesEvent::Dismissed { refocus } = event;
            this.references = None;
            if *refocus {
                this.editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
            this.popovers_changed(cx);
        });
        self.references = Some((popover, subscription));
        self.popovers_changed(cx);
    }

    /// A popover of the pane (quick fixes, the references list, rename)
    /// opened or closed: the hover card stays away while one is open.
    fn popovers_changed(&mut self, cx: &mut Context<Self>) {
        let open = self.quick_fix.is_some() || self.references.is_some() || self.rename.is_some();
        self.hover_card.update(cx, |card, cx| card.set_popover_open(open, cx));
        cx.notify();
    }

    /// The file's language server when it runs and `can` do what was asked
    /// for; else a notice says who can't `what` ("rename symbols").
    fn server_that(
        &self,
        can: impl Fn(&LspDocument, &App) -> bool,
        what: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Rc<LspDocument>> {
        if self.load_error.is_some() || self.rendered {
            return None;
        }
        let lsp = self.lsp.as_ref();
        if let Some(lsp) = lsp.filter(|lsp| can(lsp, cx)) {
            return Some(lsp.clone());
        }
        let text = match lsp.and_then(|lsp| Some((lsp.server_name(cx)?, lsp.status_label(cx).is_some()))) {
            Some((server, true)) => format!("{server} can't {what}"),
            Some((server, false)) => format!("{server} isn't running: nothing here can {what}"),
            None => format!("No language server for {}: nothing here can {what}", self.name),
        };
        notify(window, cx, NoticeLevel::Info, text);
        None
    }

    /// Go to where the type of the symbol at the cursor is defined, or to
    /// its implementation; several open as a list.
    fn go_to(&mut self, goto: Goto, window: &mut Window, cx: &mut Context<Self>) {
        let (what, title, empty) = match goto {
            Goto::TypeDefinition => ("find type definitions", "Type definitions", "No type definition found"),
            Goto::Implementation => ("find implementations", "Implementations", "No implementation found"),
        };
        let Some(doc) = self.server_that(|lsp, cx| lsp.has_goto(goto, cx), what, window, cx) else {
            return;
        };
        let (rope, offset) = {
            let editor = self.editor.read(cx);
            (editor.text().clone(), editor.cursor())
        };
        let places = doc.goto(goto, &rope, offset, cx);
        self.lsp_request = cx.spawn_in(window, async move |this, cx| {
            let places = places.await;
            let _ = this.update_in(cx, |this, window, cx| match places {
                Err(err) => notify(window, cx, NoticeLevel::Error, lsp::error_text(&err)),
                Ok(places) if places.is_empty() => notify(window, cx, NoticeLevel::Info, empty),
                Ok(mut places) if places.len() == 1 => {
                    let place = places.remove(0);
                    let workspace = this.deps.workspace.clone();
                    // After this pane's update: the workspace reads its panes.
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| {
                            workspace.open_file_at(place.path, place.line, place.col, window, cx)
                        });
                    });
                }
                Ok(places) => this.open_places(title, empty, Task::ready(Ok(places)), offset, window, cx),
            });
        });
    }

    /// The rename popover for the symbol at the cursor, once the language
    /// server has said what a rename there renames.
    pub fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.server_that(LspDocument::has_rename, "rename symbols", window, cx) else {
            return;
        };
        let (rope, offset) = {
            let editor = self.editor.read(cx);
            (editor.text().clone(), editor.cursor())
        };
        let prepared = doc.prepare_rename(&rope, offset, cx);
        self.lsp_request = cx.spawn_in(window, async move |this, cx| {
            let prepared = prepared.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Typed on meanwhile: the answer is about another text.
                if *this.editor.read(cx).text() != rope {
                    return;
                }
                match prepared {
                    Ok(Some(target)) => this.open_rename(doc, rope, target, window, cx),
                    Ok(None) => notify(window, cx, NoticeLevel::Info, "Nothing to rename here"),
                    Err(err) => {
                        notify(window, cx, NoticeLevel::Error, format!("Can't rename: {}", lsp::error_text(&err)))
                    }
                }
            });
        });
    }

    fn open_rename(
        &mut self,
        doc: Rc<LspDocument>,
        rope: input::Rope,
        target: RenameTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = RenameRequest { editor: self.editor.clone(), doc, rope, target };
        let popover = cx.new(|cx| RenamePopover::new(request, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &RenameEvent, window, cx| {
            let RenameEvent::Dismissed { refocus } = event;
            this.rename = None;
            if *refocus {
                this.editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
            this.popovers_changed(cx);
        });
        self.rename = Some((popover, subscription));
        self.popovers_changed(cx);
    }

    /// Format the file with its language server.
    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.server_that(LspDocument::has_formatting, "format documents", window, cx) else {
            return;
        };
        let format = doc.format(cx);
        self.lsp_request = cx.spawn_in(window, async move |this, cx| {
            if let Err(err) = format.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let text = format!("Could not format {}: {}", this.name, lsp::error_text(&err));
                    notify(window, cx, NoticeLevel::Error, text);
                });
            }
        });
    }

    /// The file's language server, for the flight sheet's Symbols tab.
    pub(crate) fn language_server(&self) -> Option<Rc<LspDocument>> {
        self.lsp.clone().filter(|_| self.load_error.is_none())
    }

    /// The file's folders, its icon and name, then the definition the cursor
    /// is in (`{} Queue::submit`), from the highlighter's syntax tree.
    fn render_breadcrumb(&self, cx: &App) -> Div {
        let t = tokens(cx);
        // The project's name leads the top strip's path; the pane's starts at
        // the project's folders.
        // On a remote host, the host and folder lead as one crumb.
        let lead = crate::remote::file_crumb_lead(&self.path, &t);
        let parts = match lead {
            Some(_) => std::slice::from_ref(&self.name),
            None => self.crumbs.get(1..).unwrap_or_default(),
        };
        let led = lead.is_some();
        let last = parts.len().saturating_sub(1);
        let chevron = || Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.line_number);
        let symbol = (!self.rendered && self.load_error.is_none())
            .then(|| {
                let editor = self.editor.read(cx);
                editor.symbol_at(editor.cursor())
            })
            .flatten();
        h_flex()
            .flex_none()
            .h(px(28.))
            .px(px(16.))
            .gap(px(6.))
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(t.text_muted)
            .children(lead)
            .children(parts.iter().enumerate().map(|(ix, part)| {
                h_flex()
                    .gap(px(6.))
                    .flex_none()
                    .when(ix > 0 || led, |this| this.child(chevron()))
                    .when(ix == last, |this| {
                        this.child(file_icon(&self.path, t.text_secondary, &t).flex_none().size(px(12.)))
                    })
                    .child(
                        div()
                            .when(ix == last, |this| this.text_color(t.text_secondary))
                            .child(part.clone()),
                    )
            }))
            .when_some(symbol, |this, symbol| {
                this.child(chevron())
                    .child(Icon::new(IconName::Braces).flex_none().size(px(12.)).text_color(t.text_muted))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_color(t.text_secondary)
                            .child(symbol),
                    )
            })
    }
}

/// The indent the editor is configured with.
const INDENT: &str = "Spaces: 4";

/// The breadcrumb for `path`: the folder's name, then each path component.
pub(crate) fn crumbs_for(project: &Project, path: &Path) -> Vec<SharedString> {
    let relative = project
        .relative(path)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    std::iter::once(project.name())
        .chain(relative.split('/').map(|part| SharedString::from(part.to_owned())))
        .collect()
}

/// Read `path` as UTF-8, normalising line endings to `\n`.
pub(crate) fn read_text(path: &Path) -> Result<(String, LineEnding), SharedString> {
    if path.as_os_str().is_empty() {
        return Err("No file".into());
    }
    // Files on SSH hosts come over SFTP.
    let bytes = match crate::remote::fs::read(path) {
        Some(read) => read.map_err(SharedString::from)?,
        None => {
            let metadata = std::fs::metadata(path).map_err(|err| SharedString::from(err.to_string()))?;
            if metadata.len() > MAX_FILE_BYTES {
                return Err(format!("{} MB is too large to open", metadata.len() / 1024 / 1024).into());
            }
            std::fs::read(path).map_err(|err| SharedString::from(err.to_string()))?
        }
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| SharedString::from("This file is binary or not UTF-8 encoded"))?;
    if text.contains("\r\n") {
        Ok((text.replace("\r\n", "\n"), LineEnding::Crlf))
    } else {
        Ok((text, LineEnding::Lf))
    }
}

impl EventEmitter<PanelEvent> for FilePanel {}

impl Focusable for FilePanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.rendered
            && let Some(image) = &self.image
        {
            image.read(cx).focus_handle(cx)
        } else if self.rendered || self.load_error.is_some() {
            self.focus_handle.clone()
        } else {
            self.editor.read(cx).focus_handle(cx)
        }
    }
}

impl BasePanel for FilePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        panel_state(
            PANEL_NAME,
            &FileState {
                path: self.path.clone(),
                rendered: self.rendered,
            },
        )
    }
}

impl Panel for FilePanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.file_name())
    }

    /// Icon, name and the unsaved dot. Colour and weight come from the tab.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex()
            .gap(px(7.))
            .child(file_icon(&self.path, t.text_secondary, &t).size(px(14.)))
            .child(div().min_w_0().truncate().child(self.name.clone()))
            .when(self.dirty, |this| {
                this.child(div().size(px(6.)).flex_none().rounded_full().bg(t.accent))
            })
    }

    /// The header meta, as the design orders it: the markdown mode switch,
    /// the language server's status ("● clangd 19", with language, indent,
    /// encoding and line endings in its tooltip) and the "N vs index" chip.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let markdown = self.is_markdown();
        let rendered = self.rendered;
        let this = cx.weak_entity();
        let segments = (markdown || self.is_svg()).then(|| {
            let shown = ease(
                ease_id("file-md-mode", cx.entity_id().as_u64()),
                if rendered { 0. } else { 1. },
                SELECT_EASE,
                window,
                cx,
            );
            let segment = |id: &'static str, label: &'static str, on: f32, value: bool| {
                let this = this.clone();
                div()
                    .id(id)
                    .h(px(22.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(t.panel_bg.opacity(on))
                    .text_color(mix(t.text_muted, t.text, on))
                    .when(on > 0.5, |this| this.shadow_sm())
                    .hover(|style| style.text_color(t.text))
                    .child(label)
                    .on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.set_rendered(value, window, cx));
                    })
            };
            h_flex()
                .p(px(2.))
                .gap(px(2.))
                .rounded(t.radius_control)
                .bg(t.raised_bg)
                .text_size(t.status_size)
                .child(segment("md-rendered", if markdown { "Rendered" } else { "Image" }, 1. - shown, true))
                .child(segment("md-source", "Source", shown, false))
        });
        let details = self.details.clone();
        let lsp_status = self.lsp_status.clone().filter(|_| !rendered && self.load_error.is_none());
        Some(
            h_flex()
                .gap(px(8.))
                .text_size(t.status_size)
                .text_color(t.text_muted)
                .children(segments)
                .when_some(lsp_status, |row, status| {
                    row.child(
                        h_flex()
                            .id("file-lsp")
                            .flex_none()
                            .gap(px(6.))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(20.))
                            .bg(t.pill_bg)
                            .text_color(t.text_secondary)
                            .child(div().flex_none().size(px(6.)).rounded_full().bg(t.status_done))
                            .child(status)
                            .managed_tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx)),
                    )
                })
                .when(self.tracked && !self.hunks.is_empty(), |row| {
                    row.child(
                        h_flex()
                            .flex_none()
                            .gap(px(5.))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(20.))
                            .bg(t.git_modified.opacity(0.12))
                            .text_color(t.git_modified)
                            .child(Icon::new(IconName::GitCompare).size(px(12.)))
                            .child(self.diff_label.clone()),
                    )
                })
                // The host, for a file on a remote host.
                .children(crate::remote::host_badge(&self.path, &t)),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ask_to_close(window, cx)
    }
}

impl Render for FilePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // The bar offering to install the file's missing language server.
        let missing = (self.lsp_missing && !self.rendered && self.load_error.is_none())
            .then(|| self.lsp.as_ref().and_then(|lsp| lsp.missing(cx)))
            .flatten();
        let server_bar = match missing {
            Some(missing) => server_bar::render(&missing, cx.entity_id(), cx),
            None => {
                server_bar::forget(cx.entity_id());
                None
            }
        };
        let body = if self.rendered
            && let Some(image) = &self.image
        {
            image.clone().into_any_element()
        } else if let Some(error) = self.load_error.clone() {
            v_flex()
                .id("file-error")
                .track_focus(&self.focus_handle)
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .text_color(t.text_muted)
                .child(Icon::new(IconName::FileX).size(px(24.)).text_color(t.text_muted))
                .child(div().text_color(t.text_secondary).child(self.path.to_string_lossy().into_owned()))
                .child(error)
                .into_any_element()
        } else if self.rendered
            && let Some(view) = &self.rendered_view
        {
            div()
                .id("file-rendered")
                .track_focus(&self.focus_handle)
                .size_full()
                .child(
                    TextView::new(view)
                        .px(px(20.))
                        .py(px(16.))
                        .scrollable(true)
                        .selectable(true),
                )
                .into_any_element()
        } else {
            // The design's first line sits right under the breadcrumb, so the
            // editor gets the XSmall paddings (none above or below the text,
            // 4px on the left); the 2px here make the left inset the design's
            // 6px, which puts the git marks and the code where it has them.
            div()
                .size_full()
                .pl(px(2.))
                .child(
                    Editor::new(&self.editor)
                        .bordered(false)
                        .xsmall()
                        .line_height(t.editor_line_height)
                        .h_full()
                        .context_menu({
                            let this = cx.weak_entity();
                            move |menu, _, cx| match this.upgrade() {
                                Some(this) => this.read(cx).context_menu(menu, cx),
                                None => menu,
                            }
                        }),
                )
                .into_any_element()
        };

        v_flex()
            .key_context(FILE_CONTEXT)
            .size_full()
            // The design's body padding, which also keeps the gutter's square
            // fill off the pane's rounded bottom corner.
            .py(px(4.))
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| this.save(window, cx)))
            .on_action(cx.listener(|this, _: &CloseFile, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(false, cx)))
            .on_action(cx.listener(|this, _: &CopyRelativePath, _, cx| this.copy_path(true, cx)))
            .on_action(cx.listener(|this, _: &RevealInFiles, window, cx| this.reveal_in_files(window, cx)))
            .on_action(cx.listener(|this, _: &OpenTerminalHere, window, cx| this.open_terminal_here(window, cx)))
            .on_action(cx.listener(|this, _: &AskAgentAboutSelection, window, cx| {
                this.ask_agent_about_selection(window, cx)
            }))
            .on_action(cx.listener(|this, _: &QuickFix, window, cx| this.open_quick_fix(window, cx)))
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| {
                let offset = this.editor.read(cx).cursor();
                this.open_references(offset, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToTypeDefinition, window, cx| {
                this.go_to(Goto::TypeDefinition, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToImplementation, window, cx| {
                this.go_to(Goto::Implementation, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RenameSymbol, window, cx| this.start_rename(window, cx)))
            .on_action(cx.listener(|this, _: &FormatDocument, window, cx| this.format(window, cx)))
            // Escape closes signature help on its way to the editor.
            .capture_action(cx.listener(|this, _: &input::Escape, _, cx| {
                this.signature_help.update(cx, |help, cx| help.dismiss(cx));
            }))
            .on_action(cx.listener(|this, _: &ShowDisassembly, window, cx| {
                if this.load_error.is_none() && !this.rendered {
                    // After this pane's update: it reads the cursor.
                    let file = cx.entity();
                    window.defer(cx, move |window, cx| crate::panes::disasm::show_for_file(&file, window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &debugger::ToggleBreakpoint, _, cx| {
                if this.load_error.is_none() && !this.rendered {
                    EditorDebug::toggle_at_cursor(&this.path, &this.editor, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleMarkdownMode, window, cx| {
                let rendered = !this.rendered;
                this.set_rendered(rendered, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenMarkdownPreview, window, cx| {
                if this.is_markdown() {
                    this.set_rendered(true, window, cx)
                } else {
                    cx.propagate();
                }
            }))
            .child(self.render_breadcrumb(cx))
            .children(server_bar)
            .child(div().flex_1().min_h_0().child(body))
            .when_some(self.quick_fix.as_ref(), |this, (popover, _)| this.child(quick_fix::overlay(popover, cx)))
            .when_some(self.references.as_ref(), |this, (popover, _)| this.child(references::overlay(popover, cx)))
            .when_some(self.rename.as_ref(), |this, (popover, _)| this.child(rename::overlay(popover, cx)))
            .when(!self.rendered && self.load_error.is_none(), |this| {
                this.child(self.hover_card.clone()).child(self.signature_help.clone())
            })
            .when(!self.rendered && self.load_error.is_none(), |this| {
                this.relative()
                    .children(debugger::toolbar::for_file_pane(
                        &self.path,
                        cx.entity_id(),
                        &self.deps.workspace,
                        cx,
                    ))
                    .children(self.debug.overlay(cx))
            })
    }
}
