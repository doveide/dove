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
    text::{TextView, TextViewState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{
        AskAgentAboutSelection, CloseFile, CopyPath, CopyRelativePath, FILE_CONTEXT, FindReferences, FormatDocument, GoToImplementation,
        GoToTypeDefinition, KeepChanges, OpenMarkdownPreview, OpenTerminalHere, QuickFix, RenameSymbol, RevealInFiles, SaveFile,
        ShowDisassembly, ToggleMarkdownMode,
    },
    chrome::{
        confirm::Confirm,
        hover_card::{HoverAsk, HoverCard, HoverCardEvent, HoverCardRequest},
        quick_fix::{self, QuickFix as QuickFixPopover, QuickFixEvent, QuickFixRequest},
        references::{self, ReferencesEvent, ReferencesPopover, ReferencesRequest},
        rename::{self, RenameEvent, RenamePopover, RenameRequest},
        server_bar,
        signature_help::SignatureHelp,
    },
    lsp::{self, Goto, LspDocument, Reference, RenameTarget},
    panes::{
        FileState, PaneDeps, SELECT_EASE, build,
        debug::{self as debugger, editor::EditorDebug},
        ease, ease_id, file_icon,
        image_view::{self, ImageView, Kind as ImageKind},
        language_for, language_label, mix, panel_state,
        problems::{self, EditorProblems},
    },
    project::{NoticeLevel, Project, ProjectEvent},
    theme::tokens,
    workspace::notify,
};

mod agent_changes;
mod ai_change;
mod ask;
mod blame;
mod caret;
mod comments;
mod disk;
mod editorconfig;
mod explain;
mod find;
mod gutter;
mod hunks;
mod inline_edit;
mod lightbulb;
mod markdown_images;
mod menus;
mod minimap;
mod peek;
pub(crate) mod prefs;
mod states;
mod toolbar;
mod typing;
mod views;

use agent_changes::AgentChanges;
pub(crate) use agent_changes::agent_editing_line;
pub(crate) use ask::Ask;
pub(crate) use explain::{cost_text, model_and_cost};

actions!(
    dove,
    [
        /// Ctrl L: the selection into the open task's composer.
        AddToChat,
        /// Alt F12: the definition in a window under the line.
        PeekDefinition,
        PeekReferences,
        PeekImplementations,
        /// Ctrl F2: a cursor on every occurrence of the word.
        ChangeAllOccurrences,
        /// Ctrl D: select the word at the caret, then add the next
        /// occurrence of the selection as another cursor.
        AddNextOccurrence,
        /// Ctrl /: comment the selected lines, or uncomment them.
        ToggleLineComment,
        /// Ctrl Shift [: fold the block around the cursor.
        FoldHere,
        /// Ctrl K Ctrl F: format the selected lines with the language server.
        /// Not a key binding: Ctrl K opens the palette at once, and the
        /// palette runs this for a Ctrl F pressed right after it.
        FormatSelection,
        /// Ctrl I: change the selected lines with the model, in place.
        ChangeLines,
    ]
);

/// Compare a `Rope` against a `&str` without allocating a contiguous `String`.
fn rope_eq_str(rope: &input::Rope, other: &str) -> bool {
    if rope.len() != other.len() {
        return false;
    }
    let mut offset = 0;
    for chunk in rope.chunks() {
        let end = offset + chunk.len();
        if other.as_bytes().get(offset..end) != Some(chunk.as_bytes()) {
            return false;
        }
        offset = end;
    }
    true
}

/// The editor's own keys (the menus show them).
pub fn init(cx: &mut App) {
    let editor = Some("DoveFile > Input");
    cx.bind_keys([
        KeyBinding::new("ctrl-l", AddToChat, editor),
        KeyBinding::new("alt-f12", PeekDefinition, editor),
        KeyBinding::new("shift-alt-f12", PeekReferences, editor),
        KeyBinding::new("ctrl-shift-f12", PeekImplementations, editor),
        KeyBinding::new("ctrl-f2", ChangeAllOccurrences, editor),
        KeyBinding::new(crate::actions::secondary!("d"), AddNextOccurrence, editor),
        // Ctrl / shows the keys (`actions::ShowKeys`); the line comment is
        // Ctrl K Ctrl C (`palette::CHORDS`).
        KeyBinding::new("ctrl-shift-[", FoldHere, editor),
        // Ctrl Y keeps the agent's change the caret is in. On the editor it
        // sits at the input's own depth, where the input's Redo would win;
        // bound after `gpui_kit::init`, it ranks above Redo, and outside a
        // change `keep_change_at_cursor` propagates so Redo runs next.
        KeyBinding::new("ctrl-y", KeepChanges, editor),
        KeyBinding::new("ctrl-y", KeepChanges, Some(FILE_CONTEXT)),
        KeyBinding::new("ctrl-i", ChangeLines, editor),
    ]);
}

/// The AI suggestion's hint: faint ghost text, then "Tab accept all  Ctrl →
/// one word  Esc dismiss · the model" (Option → on macOS: the input's next
/// word key).
fn suggestion_hint(cx: &App) -> input::InlineCompletionHint {
    let t = tokens(cx);
    let model = cx.try_global::<crate::lsp::suggest::ModelLabel>().and_then(|label| label.0.as_ref());
    let word = crate::palette::keys_in(&input::MoveToNextWord, &[FILE_CONTEXT, "Input"], cx).unwrap_or_default();
    input::InlineCompletionHint {
        ghost: t.text_faint,
        key: "Tab".into(),
        key_font: t.mono_font.clone(),
        key_text: t.text_secondary,
        key_background: t.border_subtle,
        label: "accept all".into(),
        label_font: t.ui_font.clone(),
        label_text: t.text_muted,
        more: vec![(word, "one word".into()), ("Esc".into(), "dismiss".into())],
        tail: model.map_or_else(SharedString::default, |model| format!("· {model}").into()),
    }
}

/// The completion menu as "Typing: completions and AI suggestion" draws
/// it, in `t`'s colours; the theme calls this whenever it changes.
pub(crate) fn install_completion_look(t: &crate::theme::Tokens, cx: &mut App) {
    cx.set_global(input::CompletionLook {
        background: t.raised_bg,
        border: t.border_default,
        shadow: vec![t.drop_shadow(12., 32., 0xb0)],
        radius: px(10.),
        width: px(400.),
        selected: crate::theme::with_alpha(t.blue, 0x38),
        label: t.text,
        detail: t.text_muted,
        callable: t.syntax.function,
        type_: t.syntax.type_,
        value: t.code_text,
        other: t.text_muted,
        doc_background: t.shade(0x26),
        doc_text: t.text_secondary,
        ui_font: t.ui_font.clone(),
        // 14378: the list's left edge 67px left of the caret, its top 1px
        // under the line.
        nudge: point(px(-62.5), px(-4.5)),
    });
}

pub const PANEL_NAME: &str = "dove.file";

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
    hover_card: Option<Entity<HoverCard>>,
    /// The open references popover.
    references: Option<(Entity<ReferencesPopover>, Subscription)>,
    /// The open rename popover.
    rename: Option<(Entity<RenamePopover>, Subscription)>,
    /// The signature of the call being typed, above the cursor.
    signature_help: Option<Entity<SignatureHelp>>,
    /// The language server answering a rename's preparation, a go to or a
    /// format; the next one asked replaces it.
    lsp_request: Task<()>,
    /// Formatting before a save (Settings › Editor › Format when saving).
    saving: Task<()>,
    /// Settings › General › Save automatically: the save after a pause in
    /// typing.
    auto_save: Task<()>,
    /// The coming write is an auto-save: tidying leaves the caret's line.
    auto_saving: bool,
    load_error: Option<SharedString>,
    /// A large file being read, with its progress.
    loading: Option<states::Loading>,
    /// Where to jump once a large file finishes loading.
    pending_target: Option<PendingTarget>,
    /// The size of a file that isn't text (it shows Open with system app
    /// and Show as hex).
    binary: Option<u64>,
    /// Shown, not edited: a very large file, or a hex dump. Never saved.
    view_only: bool,
    /// The image view, for a picture (by its name, or by its first bytes
    /// when the name says nothing); shown while `rendered`.
    image: Option<Entity<ImageView>>,
    hunks: Vec<Hunk>,
    /// "N vs index" for the header chip, rebuilt when the hunk count changes.
    diff_label: SharedString,
    tracked: bool,
    gutter: GutterDecorationCollection,
    ruler: OverviewRulerDecorationCollection,
    /// Bookmark gutter & scrollbar markers for this file.
    bookmark_gutter: GutterDecorationCollection,
    bookmark_ruler: OverviewRulerDecorationCollection,
    /// Inline git diff hunk preview (`dove::PreviewHunk`).
    hunk_preview: Option<hunks::HunkPreview>,
    /// Line count at the last edit, used to adjust bookmarks on line inserts/deletes.
    last_line_count: usize,
    /// The selection's mark on the scrollbar, and the range it marks.
    selection_mark: (OverviewRulerDecorationCollection, std::ops::Range<usize>),
    /// The file's build problems: squiggles and scrollbar marks.
    problems: EditorProblems,
    /// Breakpoints, the execution line and inline values (the debugger).
    debug: EditorDebug,
    /// The agents' changes to this file nobody kept or undone yet.
    agent_changes: AgentChanges,
    /// The file on disk: changes taken in, or the banner when they meet
    /// unsaved edits.
    disk: disk::DiskWatch,
    /// The open right-click menu.
    menu: Option<(Entity<crate::kit::Menu>, Subscription)>,
    /// The line whose number was right-clicked, while its menu is open.
    menu_line: Option<usize>,
    /// The symbol a right-click menu acts on, lit while it is open (10402's
    /// `spawn`); made on the first menu.
    menu_mark: Option<input::RangeDecorationCollection>,
    /// Active text highlight in rendered Markdown mode, driving its floating
    /// selection toolbar.
    rendered_selection_press: Option<Point<Pixels>>,
    rendered_selection_popup: Option<toolbar::RenderedSelectionPopup>,
    rendered_toolbar_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// Ctrl+I: its prompt, and the change waiting for Keep or Undo.
    ai: ai_change::AiEdits,
    /// The open peek window.
    peek: Option<peek::PeekView>,
    /// Where the pane was drawn, for placing what floats over the code.
    bounds: Rc<std::cell::Cell<Bounds<Pixels>>>,
    diff_task: Option<Task<()>>,
    /// The text another view of the file last gave this one: its echo is
    /// not sent back.
    synced: Option<input::Rope>,
    /// A problem left to the agent working on the file.
    waiting: Option<lightbulb::Waiting>,
    /// The find bar, kept once opened (its query stays for the next Ctrl F).
    find: Option<find::FindBar>,
    /// The find bar shows.
    find_open: bool,
    /// The working agent's caret and its card.
    caret: caret::AgentCaret,
    /// Settings › Editor as last put on the editor.
    prefs: Option<prefs::EditorPrefs>,
    /// The small overview of the file by the scrollbar (Settings › Editor ›
    /// Minimap).
    minimap: minimap::Minimap,
    /// Who changed each line: the blame column, the current line's note,
    /// the commit card and the histories.
    blame: blame::BlameView,
    /// Per-pane GPUI-free Vim modal engine adapter (#494/#30).
    vim: crate::vim::GpuiEditorAdapter,
    vim_synced_enabled: bool,
    /// Generation-checked async timer for ambiguous Vim mapping prefixes (`timeout_ms`).
    vim_timeout_task: Task<()>,
    /// Transient range highlight flashed on yanked text (`vim.highlight_yank_ms`).
    vim_yank_mark: Option<input::RangeDecorationCollection>,
    vim_yank_gen: u64,
    vim_yank_task: Task<()>,
    /// Deferred restore state: while `true`, the file has not been read from
    /// disk, highlighted, or attached to an LSP server yet; it hydrates on
    /// first display or explicit navigation.
    dormant: bool,
    _subscriptions: Vec<Subscription>,
}

impl FilePanel {
    pub fn new(deps: PaneDeps, path: PathBuf, rendered: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::restored(deps, path, rendered, window, cx);
        this.ensure_hydrated(window, cx);
        this
    }

    /// A dormant restored file tab: keeps the path and display mode for the
    /// tab bar and layout dumps without reading the file, parsing syntax, or
    /// attaching a language server until the tab is shown or navigated to.
    pub(crate) fn restored(deps: PaneDeps, path: PathBuf, rendered: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let line_number_size = tokens(cx).line_number_size;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .line_number_text_size(line_number_size)
                .indent_guides(false)
                // Ctrl F goes to the pane's find bar (find.rs), not the
                // editor's own search panel.
                .searchable(false)
                .tab_size(TabSize { tab_size: 4, hard_tabs: false })
                .soft_wrap(false)
        });
        let (gutter, ruler, bookmark_gutter, bookmark_ruler, selection_mark) = editor.update(cx, |editor, cx| {
            (
                editor.create_gutter_decorations_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
                editor.create_gutter_decorations_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            )
        });
        let root = deps.project.read(cx).root().to_path_buf();
        let problem_store = problems::store_for(&root, cx);
        let problems = EditorProblems::new(problem_store, &editor, cx);
        let debug = EditorDebug::new(&path, &editor, cx.weak_entity().into(), cx);
        let agent_changes = AgentChanges::new(&editor, cx);
        let ai = ai_change::AiEdits::new(&editor, cx);
        let disk = disk::DiskWatch::dormant(&editor, cx);
        let name: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        let crumbs = crumbs_for(deps.project.read(cx), &path);

        Self {
            deps,
            path,
            name,
            crumbs,
            editor,
            rendered_view: None,
            rendered,
            focus_handle: cx.focus_handle(),
            saved: String::new(),
            dirty: false,
            line_ending: LineEnding::Lf,
            rename: None,
            signature_help: None,
            lsp_request: Task::ready(()),
            saving: Task::ready(()),
            auto_save: Task::ready(()),
            auto_saving: false,
            lsp_status: None,
            lsp: None,
            lsp_missing: false,
            quick_fix: None,
            hover_card: None,
            references: None,
            load_error: None,
            loading: None,
            pending_target: None,
            binary: None,
            view_only: false,
            image: None,
            hunks: Vec::new(),
            diff_label: SharedString::default(),
            tracked: false,
            gutter,
            ruler,
            bookmark_gutter,
            bookmark_ruler,
            hunk_preview: None,
            last_line_count: 1,
            selection_mark: (selection_mark, 0..0),
            problems,
            debug,
            agent_changes,
            disk,
            ai,
            menu: None,
            menu_line: None,
            menu_mark: None,
            rendered_selection_press: None,
            rendered_selection_popup: None,
            rendered_toolbar_bounds: Rc::default(),
            peek: None,
            bounds: Rc::default(),
            diff_task: None,
            synced: None,
            waiting: None,
            find: None,
            find_open: false,
            caret: caret::AgentCaret::default(),
            prefs: None,
            minimap: minimap::Minimap::default(),
            blame: blame::BlameView::default(),
            vim: crate::vim::GpuiEditorAdapter::new(),
            vim_synced_enabled: false,
            vim_timeout_task: Task::ready(()),
            vim_yank_mark: None,
            vim_yank_gen: 0,
            vim_yank_task: Task::ready(()),
            dormant: true,
            _subscriptions: Vec::new(),
        }
    }

    pub(crate) fn is_dormant(&self) -> bool {
        self.dormant
    }

    fn vim_key_context(&self, cx: &App) -> Vec<dove_types::KeyContext> {
        let mut ws = dove_types::KeyContext::new();
        ws.add("Workspace");
        ws.add("DoveWorkspace");

        let mut ed = dove_types::KeyContext::new();
        ed.add("DoveFile");
        ed.add("Editor");
        let mode = self.vim.mode();
        if mode.is_vim_control() {
            ed.add("VimControl");
        }
        ed.set("vim_mode", mode.context_value());

        let editor = self.editor.read(cx);
        if self.menu.is_some() || self.quick_fix.is_some() || self.rename.is_some() || editor.completion_menu_state().open {
            ed.add("menu");
        }
        if editor.has_inline_completion() {
            ed.add("inline_suggestion");
        }
        vec![ws, ed]
    }

    fn schedule_vim_timeout(&mut self, generation: u64, ms: u32, window: &mut Window, cx: &mut Context<Self>) {
        let weak_editor = self.editor.downgrade();
        self.vim_timeout_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(u64::from(ms))).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.vim.timeout_generation() != generation {
                    return;
                }
                if let Some(editor) = weak_editor.upgrade() {
                    let ctx = this.vim_key_context(cx);
                    if this.vim.handle_timeout_editor(&editor, &ctx, window, cx) {
                        this.sync_vim_yank_highlight(window, cx);
                        cx.notify();
                    }
                }
            });
        });
    }

    fn sync_vim_yank_highlight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ranges, duration_ms)) = self.vim.take_yank_highlight() else {
            return;
        };
        if duration_ms == 0 || ranges.is_empty() {
            return;
        }
        let color = crate::theme::with_alpha(tokens(cx).accent, 0x38);
        let mark = self
            .vim_yank_mark
            .get_or_insert_with(|| self.editor.update(cx, |ed, cx| ed.create_range_decorations_collection(Vec::new(), cx)));
        let decos: Vec<input::RangeDecoration> = ranges
            .into_iter()
            .filter(|r| !r.is_empty())
            .map(|r| {
                input::RangeDecoration::new(r)
                    .with_style(input::RangeDecorationStyle::Chip { height: px(18.), radius: px(3.) })
                    .with_color(color)
            })
            .collect();
        if decos.is_empty() {
            return;
        }
        mark.set(decos, cx);
        self.vim_yank_gen = self.vim_yank_gen.wrapping_add(1);
        let generation = self.vim_yank_gen;
        self.vim_yank_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(u64::from(duration_ms))).await;
            let _ = this.update(cx, |this, cx| {
                if this.vim_yank_gen == generation
                    && let Some(mark) = &this.vim_yank_mark
                {
                    mark.set(Vec::new(), cx);
                    cx.notify();
                }
            });
        });
    }

    fn vim_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::vim::is_vim_enabled(cx) || self.rendered || self.view_only || self.load_error.is_some() {
            return;
        }
        // Only intercept keys while the code editor itself has focus (never steal keys from
        // the find bar, rename popover, quick-fix menu, or peek view).
        if !self.editor.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        let ctx = self.vim_key_context(cx);
        let handled = self.vim.handle_key_down_editor_in_context(event, &self.editor, &ctx, window, cx);
        if let Some((generation, ms)) = self.vim.take_armed_timeout() {
            self.schedule_vim_timeout(generation, ms, window, cx);
        }
        self.sync_vim_yank_highlight(window, cx);
        if handled {
            cx.stop_propagation();
            window.prevent_default();
            cx.notify();
        }
    }

    /// Hydrate a dormant restored tab: read the file, enable syntax
    /// highlighting, attach LSP/hover/diff/disk watchers, and wire up
    /// subscriptions. No-op once hydrated.
    pub(crate) fn ensure_hydrated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dormant {
            return;
        }
        self.dormant = false;
        let was_focused = self.focus_handle.is_focused(window);
        let language = language_for(&self.path);
        // A picture opens in the image view, not read as text here; an SVG
        // is text too, for its Source mode.
        let named_image = ImageKind::by_name(&self.path);
        // A large file is read off the UI thread, with its progress showing.
        let large = named_image.is_none().then(|| states::large_size(&self.path)).flatten();
        let (text, line_ending, load_error) = match named_image {
            Some(kind) if !kind.is_svg() => (String::new(), LineEnding::Lf, Some(SharedString::new_static("An image"))),
            _ if large.is_some() => (String::new(), LineEnding::Lf, None),
            _ => match read_text(&self.path) {
                Ok((text, line_ending)) => (text, line_ending, None),
                Err(err) => (String::new(), LineEnding::Lf, Some(err)),
            },
        };
        // A binary file whose name says nothing may still be a picture.
        let image_kind = named_image.or_else(|| load_error.as_ref().and_then(|_| image_view::sniff_file(&self.path)));
        let image = image_kind.map(|kind| cx.new(|cx| ImageView::new(self.path.clone(), kind, &self.deps.project, cx)));
        // Else it says it isn't text, and how big it is.
        let binary =
            (image.is_none() && load_error.as_deref() == Some(states::NOT_TEXT)).then(|| states::file_size(&self.path).unwrap_or(0));
        let is_markdown = language == "markdown";
        let rendered = (self.rendered && is_markdown) || image.is_some();
        self.rendered = rendered;
        self.rendered_selection_press = None;
        self.rendered_selection_popup = None;
        self.saved = text.clone();
        self.line_ending = line_ending;
        self.load_error = load_error;
        self.binary = binary;
        self.image = image;
        self.editor.update(cx, |editor, cx| {
            editor.set_highlighter(language, cx);
            if !text.is_empty() {
                editor.set_value(text.clone(), window, cx);
            }
        });
        self.last_line_count = self.editor.read(cx).text().lines_len();
        // Sync bookmark gutter marks on the next turn: `ensure_hydrated` runs
        // synchronously inside `Workspace::new` / `Workspace::open_file` while
        // `Workspace` is already mutably borrowed.
        let workspace_weak = self.deps.workspace.clone();
        let file_weak = cx.weak_entity();
        let path_for_bookmarks = self.path.clone();
        window.defer(cx, move |_window, cx| {
            let lines =
                workspace_weak.upgrade().map(|workspace| workspace.read(cx).bookmark_lines_for(&path_for_bookmarks)).unwrap_or_default();
            if !lines.is_empty() {
                let _ = file_weak.update(cx, |file, cx| file.set_bookmarks(&lines, cx));
            }
        });
        gutter::install(&self.editor, cx);
        self.disk.remember(&self.path);
        // Build markdown preview lazily only when rendered view is active.
        self.rendered_view = (is_markdown && self.rendered).then(|| cx.new(|cx| TextViewState::markdown(&text, cx)));
        let root = self.deps.project.read(cx).root().to_path_buf();
        let problem_store = problems::store_for(&root, cx);
        let debug_store = debugger::store(cx);
        let lsp = match self.load_error {
            // A file this large has no language server.
            None if large.is_some() => None,
            // No local language server for a file on an SSH host.
            None if crate::remote::fs::is_ssh_path(&self.path) => None,
            None => lsp::attach(&self.editor, &self.path, &root, self.deps.workspace.clone(), window, cx).map(Rc::new),
            Some(_) => None,
        };
        // The inline diagnostic pill opens the quick fix for its problem.
        let open_quick_fix: Rc<dyn Fn(usize, &mut Window, &mut App)> =
            Rc::new(|_, window, cx| window.dispatch_action(Box::new(QuickFix), cx));
        self.editor.update(cx, |editor, _| editor.set_line_annotation_click(Some(open_quick_fix)));
        let hint = suggestion_hint(cx);
        self.editor.update(cx, |editor, _| editor.set_inline_completion_hint(Some(hint)));
        let hover_card = cx.new(|cx| {
            let place = self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.path.to_string_lossy().into_owned());
            HoverCard::new(
                HoverCardRequest { editor: self.editor.clone(), place, language, doc: lsp.clone(), workspace: self.deps.workspace.clone() },
                window,
                cx,
            )
        });
        let signature_help = cx.new(|cx| SignatureHelp::new(self.editor.clone(), lsp.clone(), window, cx));
        // The card names the agent who changed a hovered line, and its
        // questions go to the agents through `send_to_agents`.
        {
            let notes = cx.weak_entity();
            let asks = cx.weak_entity();
            hover_card.update(cx, |card, _| {
                card.set_agents(
                    Rc::new(move |line, cx| notes.upgrade()?.read(cx).agent_note(line, cx)),
                    Rc::new(move |ask: HoverAsk, window, cx| {
                        let _ = asks.update(cx, |this, cx| {
                            let question = Ask::Question { prompt: ask.prompt, lines: ask.line..ask.line + 1, to: ask.agent };
                            this.send_to_agents(question, window, cx)
                        });
                    }),
                )
            });
        }

        let mut subscriptions = vec![
            cx.subscribe_in(&hover_card, window, |this, _, event: &HoverCardEvent, window, cx| {
                // Dismissed and GoToDefinition are a placed card's, which a
                // file pane's is not.
                match event {
                    HoverCardEvent::FindReferences(offset) => this.open_references(*offset, window, cx),
                    HoverCardEvent::FixWithAi { lines, instruction } => this.fix_with_ai(lines.clone(), instruction.clone(), window, cx),
                    HoverCardEvent::Explain { lines, question } => this.explain_lines(lines.clone(), question.clone(), cx),
                    HoverCardEvent::Dismissed | HoverCardEvent::GoToDefinition(_) => {}
                }
            }),
            cx.subscribe_in(&self.editor, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.on_edit(cx);
                    this.sync_views(window, cx);
                    this.schedule_auto_save(window, cx);
                }
            }),
            cx.subscribe(&self.editor, |this, _, event: &input::InputEditsEvent, cx| {
                for (edit, _) in event.edits() {
                    let new_len = edit.new_end_byte.saturating_sub(edit.start_byte);
                    this.vim.on_text_changed(edit.start_byte..edit.old_end_byte, new_len, cx);
                }
            }),
            cx.observe(&self.editor, |this, _, cx| {
                this.sync_selection_mark(cx);
                this.sync_blame_note(cx);
                this.sync_typing(cx);
                cx.notify();
            }),
            cx.subscribe(&self.deps.project, |this, project, event: &ProjectEvent, cx| {
                if matches!(event, ProjectEvent::GitChanged | ProjectEvent::RootChanged) {
                    // An `.editorconfig` written outside dove (a pull, an agent)
                    // shows up as a change: read them again.
                    prefs::forget_editorconfig();
                    this.schedule_diff(Duration::ZERO, cx);
                }
                if matches!(event, ProjectEvent::RootChanged) {
                    this.crumbs = crumbs_for(project.read(cx), &this.path);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&self.deps.project, window, |this, _, event: &ProjectEvent, window, cx| {
                if matches!(event, ProjectEvent::Tick | ProjectEvent::GitChanged) {
                    this.check_disk(window, cx);
                    this.check_waiting(window, cx);
                    this.run_waiting_ai_change(window, cx);
                    this.follow_agent(cx);
                }
            }),
            cx.observe(&problem_store, |this, _, cx| this.problems.sync(&this.path, &this.editor, cx)),
            cx.observe(&debug_store, |this, _, cx| {
                if this.debug.sync(&this.path, &this.editor, cx) {
                    if this.debug.take_gaps_changed() {
                        this.set_line_gaps(cx);
                    }
                    cx.notify();
                }
            }),
            // Settings › Editor, and the code's look, as they change.
            cx.observe_global_in::<crate::settings::store::Changed>(window, |this, window, cx| {
                this.apply_settings(window, cx);
                this.blame_setting_changed(cx);
            }),
            // The suggesting model's name, as its setting changes.
            cx.observe_global::<crate::lsp::suggest::ModelLabel>(|this, cx| {
                let hint = suggestion_hint(cx);
                this.editor.update(cx, |editor, cx| {
                    editor.set_inline_completion_hint(Some(hint));
                    cx.notify();
                });
            }),
        ];
        if lsp.is_some() {
            subscriptions.extend(Self::observe_lsp(cx));
        }
        self.hover_card = Some(hover_card);
        self.signature_help = Some(signature_help);
        self.lsp = lsp;
        self._subscriptions = subscriptions;
        self.apply_settings(window, cx);
        self.schedule_diff(Duration::ZERO, cx);
        self.problems.sync(&self.path, &self.editor, cx);
        self.debug.sync(&self.path, &self.editor, cx);
        if self.debug.take_gaps_changed() {
            self.set_line_gaps(cx);
        }
        self.agent_changes.schedule(cx);
        if let Some(total) = large {
            self.start_loading(total, window, cx);
        }
        self.lsp_status = self.lsp.as_ref().and_then(|lsp| lsp.status_label(cx));
        self.lsp_missing = self.lsp.as_ref().is_some_and(|lsp| lsp.missing(cx).is_some());
        views::register(cx.weak_entity(), None, &self.path, cx);
        let id = cx.entity_id();
        cx.on_release(move |_, _| server_bar::forget(id)).detach();
        if was_focused {
            self.focus_handle(cx).focus(window, cx);
        }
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

    /// The root of the project the file is open in (whose settings apply).
    pub(crate) fn project_root(&self, cx: &App) -> PathBuf {
        self.deps.project.read(cx).root().to_path_buf()
    }

    /// Put Settings › Editor (this project's values over the user's) on the
    /// editor: indentation, closing brackets, wrapping, line numbers, indent
    /// guides, whitespace, the change markers and the minimap. Only what
    /// changed is touched (wrapping resets the sideways scroll).
    fn apply_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prefs = prefs::EditorPrefs::read(Some(&self.project_root(cx)));
        let indent = crate::shell::indent::indent_of(self, cx);
        let before = self.prefs.replace(prefs.clone());
        let changed = |field: fn(&prefs::EditorPrefs) -> bool| before.as_ref().is_none_or(|before| field(before) != field(&prefs));
        let wrap = changed(|prefs| prefs.wrap);
        let markers = changed(|prefs| prefs.git_gutter);
        self.minimap.on = prefs.minimap;
        self.editor.update(cx, |editor, cx| {
            editor.set_tab_size(TabSize { tab_size: indent.size, hard_tabs: indent.tabs }, cx);
            editor.set_auto_close(prefs.close_brackets, window, cx);
            if wrap {
                editor.set_soft_wrap(!self.view_only && prefs.wrap, window, cx);
            }
            editor.set_line_number(prefs.line_numbers != prefs::LineNumbers::Off, window, cx);
            editor.set_relative_line_numbers(prefs.line_numbers == prefs::LineNumbers::Relative, cx);
            editor.set_indent_guides(prefs.indent_guides, window, cx);
            editor.set_show_whitespaces(prefs.whitespace != prefs::Whitespace::Never, window, cx);
            editor.set_whitespace_in_selections(prefs.whitespace == prefs::Whitespace::InSelections, cx);
            editor.set_padding_right(prefs.minimap.then_some(px(minimap::WIDTH + 12.)), cx);
            // A clean editor view is reused as it was drawn: the code font,
            // its size and ligatures come from the theme, so draw it again.
            cx.notify();
        });
        if markers && before.is_some() {
            self.schedule_diff(Duration::ZERO, cx);
        }
        if before.is_some() && !self.agent_changes.hunks().is_empty() {
            self.set_line_gaps(cx);
        }
        cx.notify();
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
        if self.dormant {
            self.path = path;
            self.name = self.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
            self.crumbs = crumbs_for(self.deps.project.read(cx), &self.path);
            cx.emit(PanelEvent::LayoutChanged);
            cx.notify();
            return;
        }
        // The store observer is there when the pane opened with a server.
        let had_lsp = self.lsp.is_some();
        if let Some(lsp) = self.lsp.take() {
            lsp.detach(&self.editor, cx);
        }
        let old = std::mem::replace(&mut self.path, path);
        views::register(cx.weak_entity(), Some(&old), &self.path, cx);
        self.name = self.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        self.crumbs = crumbs_for(self.deps.project.read(cx), &self.path);
        let language = language_for(&self.path);
        self.editor.update(cx, |editor, cx| editor.set_highlighter(language, cx));
        // A markdown file builds its rendered view lazily only while rendered; another loses it.
        if language == "markdown" {
            if self.rendered && self.rendered_view.is_none() {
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
        if let Some(help) = &self.signature_help {
            help.update(cx, |help, cx| help.set_doc(doc, cx));
        }
        if self.lsp.is_some() && !had_lsp {
            let subscriptions = Self::observe_lsp(cx);
            self._subscriptions.extend(subscriptions);
        }
        self.lsp_status = self.lsp.as_ref().and_then(|lsp| lsp.status_label(cx));
        self.lsp_missing = self.lsp.as_ref().is_some_and(|lsp| lsp.missing(cx).is_some());
        // Breakpoints and problems are kept by path.
        self.debug = EditorDebug::new(&self.path, &self.editor, cx.weak_entity().into(), cx);
        self.debug.sync(&self.path, &self.editor, cx);
        if self.debug.take_gaps_changed() {
            self.set_line_gaps(cx);
        }
        self.problems.sync(&self.path, &self.editor, cx);
        self.schedule_diff(Duration::ZERO, cx);
        self.disk.remember(&self.path);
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
        language_for(&self.path) == "markdown"
    }

    /// Whether this is an SVG, shown as an image or as its source.
    fn is_svg(&self) -> bool {
        self.image.is_some() && self.load_error.is_none()
    }

    /// Whether the buffer has changes not yet saved.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The editor's text when it differs from the file as last saved or
    /// read, checked now: `is_dirty` follows the editor's change events, so
    /// it lags an edit made earlier in the same update.
    pub fn unsaved_text(&self, cx: &App) -> Option<String> {
        if self.dormant {
            return None;
        }
        let text = self.editor.read(cx).text();
        (*text != self.saved.as_str()).then(|| text.to_string())
    }

    /// Read the file again (the debugger wrote a frame's disassembly to it
    /// anew), unless the buffer has changes of its own.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dormant || self.dirty {
            return;
        }
        let Ok((text, line_ending)) = read_text(&self.path) else { return };
        if text == self.saved && self.load_error.is_none() {
            return;
        }
        self.line_ending = line_ending;
        self.load_error = None;
        self.saved = text.clone();
        self.disk.remember(&self.path);
        self.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.on_edit(cx);
        // The buffer is the file on disk again (see `disk_changed`).
        if let Some(lsp) = &self.lsp {
            lsp.saved(cx);
        }
        self.sync_views(window, cx);
        cx.notify();
    }

    /// The cursor's 1-based line and column.
    pub fn cursor(&self, cx: &App) -> (u32, u32) {
        let position = self.editor.read(cx).cursor_position();
        (position.line + 1, position.character + 1)
    }

    /// The currently visible 1-based inclusive line range, `None` before layout.
    #[cfg(automation)]
    pub fn visible_lines(&self, cx: &App) -> Option<(u32, u32)> {
        let range = self.editor.read(cx).visible_row_range()?;
        (!range.is_empty()).then_some((range.start as u32 + 1, range.end as u32))
    }

    /// Put the cursor on 1-based `line`:`col` (0: unknown) and scroll it
    /// into view, showing the source of a rendered markdown file.
    pub fn goto(&mut self, line: u32, col: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.place(line, col, true, window, cx);
    }

    /// [`Self::goto`] without focusing the editor, so it draws no caret: the
    /// debugger's stop in the Run view (the design shows none on the paused
    /// line).
    pub fn show_line(&mut self, line: u32, col: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.place(line, col, false, window, cx);
    }

    /// Select and highlight 1-based inclusive lines `start_line..=end_line`
    /// and frame that section in the viewport, showing the source of a
    /// rendered markdown file.
    pub fn select_lines(&mut self, start_line: u32, end_line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
        if self.load_error.is_some() || start_line == 0 {
            return;
        }
        let end_line = end_line.max(start_line);
        if self.is_loading() {
            self.pending_target = Some(PendingTarget::Range { start_line, end_line });
            return;
        }
        self.pending_target = None;
        self.set_rendered(false, window, cx);
        select_and_frame_editor_range(self.editor.clone(), start_line, end_line, window, cx);
    }

    pub(super) fn apply_pending_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.pending_target.take() else {
            return;
        };
        match target {
            PendingTarget::Place { line, col, focus } => self.place(line, col, focus, window, cx),
            PendingTarget::Range { start_line, end_line } => self.select_lines(start_line, end_line, window, cx),
        }
    }

    fn place(&mut self, line: u32, col: u32, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
        if self.load_error.is_some() {
            return;
        }
        if self.is_loading() {
            self.pending_target = Some(PendingTarget::Place { line, col, focus });
            return;
        }
        self.pending_target = None;
        self.set_rendered(false, window, cx);
        let position = input::Position::new(line.saturating_sub(1), col.saturating_sub(1));
        let place = move |editor: &mut EditorState, window: &mut Window, cx: &mut Context<EditorState>| {
            if focus {
                editor.set_cursor_position(position, window, cx);
            } else {
                let offset = editor.text().position_to_offset(&position);
                editor.set_selected_range(offset..offset, cx);
            }
        };
        self.editor.update(cx, |editor, cx| place(editor, window, cx));
        // A pane opened just now has not been laid out, so the editor could
        // not scroll yet: move again once it has drawn.
        let editor = self.editor.clone();
        window.on_next_frame(move |window, cx| {
            editor.update(cx, |editor, cx| place(editor, window, cx));
        });
    }

    fn file_name(&self) -> SharedString {
        self.name.clone()
    }

    fn on_edit(&mut self, cx: &mut Context<Self>) {
        let dirty = if self.view_only { false } else { !rope_eq_str(self.editor.read(cx).text(), &self.saved) };
        if dirty != self.dirty {
            self.dirty = dirty;
            cx.emit(PanelEvent::LayoutChanged);
        }
        if self.rendered
            && let Some(view) = &self.rendered_view
        {
            let text = self.editor.read(cx).text().to_string();
            view.update(cx, |view, cx| view.set_text(&text, cx));
        }
        // Settings › Editor › Change markers: after a pause in typing, or
        // only when the file is saved.
        let prefs = self.prefs.clone().unwrap_or_else(|| prefs::EditorPrefs::read(Some(&self.project_root(cx))));
        if !prefs.gutter_on_save {
            self.schedule_diff(Duration::from_millis(prefs.gutter_delay_ms), cx);
        }
        self.debug.edited(&self.path, &self.editor, cx);
        let new_line_count = self.editor.read(cx).text().lines_len();
        let line_delta = new_line_count as isize - self.last_line_count as isize;
        self.last_line_count = new_line_count;
        if line_delta != 0 {
            let cursor_line = self.editor.read(cx).cursor_position().line as usize;
            let edit_line = bookmark_edit_line(cursor_line, line_delta);
            let path = self.path.clone();
            let workspace = self.deps.workspace.clone();
            cx.defer(move |cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.adjust_bookmarks_for_edit(&path, edit_line, line_delta, cx));
            });
        }
        if self.hunk_preview.take().is_some() {
            self.set_line_gaps(cx);
        }
        self.agent_changes.schedule(cx);
        self.check_ai_change(cx);
        self.track_next_edit(cx);
        self.refresh_find(false, cx);
        cx.notify();
    }

    /// Recompute the gutter against the git index after `delay`.
    fn schedule_diff(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if self.view_only || self.editor.read(cx).text().len() > states::LOAD_IN_BACKGROUND as usize {
            self.set_hunks(Vec::new(), false, cx);
            return;
        }
        let project = self.deps.project.read(cx);
        let (Some(root), Some(relative)) = (project.git_root().map(Path::to_path_buf), project.git_relative(&self.path)) else {
            self.set_hunks(Vec::new(), false, cx);
            self.refresh_blame(cx);
            return;
        };
        // Materialize the rope only after the debounce window fires so rapid
        // typing never clones a multi-megabyte buffer for cancelled timers.
        self.diff_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(text) = this.read_with(cx, |this, cx| {
                let rope = this.editor.read(cx).text();
                (rope.len() <= states::LOAD_IN_BACKGROUND as usize).then(|| rope.to_string())
            }) else {
                return;
            };
            let Some(text) = text else {
                return;
            };
            let result = cx.background_executor().spawn(async move { dove_git::diff_against_index(&root, &relative, &text) }).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Some(hunks)) => this.set_hunks(hunks, true, cx),
                Ok(None) => this.set_hunks(Vec::new(), false, cx),
                Err(err) => {
                    log::warn!("git diff failed: {err:#}");
                    this.set_hunks(Vec::new(), false, cx);
                }
            });
            // The text or git changed: so may the blame, when it shows (not
            // when only an agent's marks moved, which also sets the hunks).
            let _ = this.update(cx, |this, cx| this.refresh_blame(cx));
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
            // An agent's change wears the agent's mark, not git's.
            if (hunk.start..hunk.start + hunk.lines.max(1)).any(|line| self.agent_changes.covers(line)) {
                continue;
            }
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
                    let color = if hunk.kind == HunkKind::Added { t.git_added } else { t.git_modified };
                    (start..end, color)
                }
                HunkKind::Deleted => {
                    let offset = if hunk.start >= lines { total } else { rope.line_start_offset(hunk.start) };
                    (offset..offset, t.git_deleted)
                }
            };
            marks.push(GutterDecoration::new(range.clone()).with_color(color));
            ruler.push(OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Left).with_color(color));
        }
        // Settings › Editor › Show changes next to line numbers: off, no
        // marks in the gutter or on the scrollbar.
        if self.prefs.as_ref().is_some_and(|prefs| !prefs.git_gutter) {
            marks.clear();
            ruler.clear();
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
        if self.dormant {
            return;
        }
        self.save_then(false, window, cx);
    }

    /// [`Self::save`], and with `close` remove the pane once the file is
    /// written.
    fn save_then(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A hex dump or a read-only large file is never written back.
        if self.load_error.is_some() || self.view_only || self.is_loading() {
            return;
        }
        let format_on_save = prefs::EditorPrefs::read(Some(&self.project_root(cx))).format_on_save;
        let formatter = self.lsp.clone().filter(|lsp| format_on_save && lsp.has_formatting(cx));
        let Some(formatter) = formatter else {
            self.write(window, cx);
            if close && !self.dirty {
                self.remove(window, cx);
            }
            return;
        };
        let format = formatter.format(crate::shell::indent::indent_of(self, cx), cx);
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

    /// Settings › General › Save automatically: save once typing has paused
    /// for the set time (nothing when it is off or nothing changed).
    fn schedule_auto_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let delay: u64 = crate::settings::store::get(crate::pages::settings::general::AUTO_SAVE, Some(&self.project_root(cx)));
        if delay == 0 || !self.dirty {
            self.auto_save = Task::ready(());
            return;
        }
        let pause = cx.background_executor().timer(Duration::from_millis(delay));
        self.auto_save = cx.spawn_in(window, async move |this, cx| {
            pause.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // A change on disk waits for the banner's choice: one not
                // seen yet is looked at first, and shows the banner.
                if !this.dirty || this.disk.conflict.is_some() {
                    return;
                }
                if this.disk.moved(&this.path) {
                    this.check_disk(window, cx);
                } else {
                    this.auto_saving = true;
                    this.save(window, cx);
                }
            });
        });
    }

    /// Settings › General's "Remove trailing spaces when saving" and "End
    /// files with a new line", or what the file's `.editorconfig` says of
    /// them, applied to the buffer before it is written: one edit, so one
    /// undo takes it back. An auto-save leaves the caret's line as it is.
    fn tidy(&mut self, auto: bool, window: &mut Window, cx: &mut Context<Self>) {
        use crate::{pages::settings::general, settings::store};
        use dove_lsp::lsp_types;
        let root = self.project_root(cx);
        let (trim, newline) = editorconfig::tidy_for(&self.path);
        let trim = trim.unwrap_or_else(|| store::get(general::TRIM_TRAILING, Some(&root)));
        let newline = newline.unwrap_or_else(|| store::get(general::FINAL_NEWLINE, Some(&root)));
        if !trim && !newline {
            return;
        }
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let keep = auto.then(|| editor.cursor());
        let Some((range, new_text)) = general::tidied(&rope.to_string(), trim, newline, keep) else {
            return;
        };
        let caret = general::caret_after(editor.cursor(), &range, new_text.len());
        let edit = vec![lsp_types::TextEdit::new(
            lsp_types::Range::new(rope.offset_to_position(range.start), rope.offset_to_position(range.end)),
            new_text,
        )];
        self.editor.update(cx, |editor, cx| {
            editor.apply_lsp_edits(&edit, window, cx);
            editor.set_selected_range(caret..caret, cx);
        });
    }

    /// Write the buffer to disk.
    fn write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let auto = std::mem::take(&mut self.auto_saving);
        self.tidy(auto, window, cx);
        let text = self.editor.read(cx).text().to_string();
        let on_disk = match self.line_ending {
            LineEnding::Lf => text.clone(),
            LineEnding::Crlf => text.replace('\n', "\r\n"),
        };
        // Files on SSH hosts are written over SFTP.
        let written = crate::remote::fs::write(&self.path, on_disk.as_bytes()).unwrap_or_else(|| std::fs::write(&self.path, &on_disk));
        match written {
            Ok(()) => {
                self.saved = text;
                self.saved_in_other_views(cx);
                self.disk.remember(&self.path);
                self.clear_disk_conflict(cx);
                self.dirty = false;
                // An `.editorconfig` changed the indentation of its files.
                if self.path.file_name().is_some_and(|name| name == ".editorconfig") {
                    prefs::forget_editorconfig();
                    crate::settings::store::reload(cx);
                }
                if let Some(image) = &self.image {
                    image.update(cx, |image, cx| image.show_source(None, cx));
                }
                self.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                self.schedule_diff(Duration::ZERO, cx);
                let root = self.deps.project.read(cx).root().to_path_buf();
                build::file_saved(root, cx);
                super::tests::file_saved(&self.path, cx);
                crate::flow_triggers::file_saved(&self.path, cx);
                crate::settings::store::file_saved(&self.path, cx);
                if let Some(lsp) = &self.lsp {
                    lsp.saved(cx);
                }
                cx.emit(PanelEvent::LayoutChanged);
                cx.notify();
            }
            Err(err) => notify(window, cx, NoticeLevel::Error, format!("Could not save {}: {err}", self.path.display())),
        }
    }

    fn set_rendered(&mut self, rendered: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
        if !(self.is_markdown() || self.is_svg()) || self.rendered == rendered {
            return;
        }
        self.rendered = rendered;
        self.rendered_selection_press = None;
        self.rendered_selection_popup = None;
        if rendered {
            let text = self.editor.read(cx).text().to_string();
            if self.is_markdown() {
                if let Some(view) = &self.rendered_view {
                    view.update(cx, |view, cx| view.set_text(&text, cx));
                } else {
                    self.rendered_view = Some(cx.new(|cx| TextViewState::markdown(&text, cx)));
                }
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

    /// `dove::CopyFileLocation`: copy `<relative_path>:<1-based_line>` (or
    /// `<absolute_path>:<line>` outside the project root) and show a toast.
    pub(crate) fn copy_file_location(&self, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.cursor_line(cx);
        let root = self.deps.project.read(cx).root().to_path_buf();
        let location = crate::bookmarks::format_file_location(&self.path, Some(&root), line);
        cx.write_to_clipboard(ClipboardItem::new_string(location.clone()));
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, format!("Copied {location}"));
    }

    /// 0-based line number of the editor's current cursor.
    pub(crate) fn cursor_line(&self, cx: &App) -> usize {
        self.editor.read(cx).cursor_position().line as usize
    }

    /// Text of 0-based `line` in the live editor buffer, when hydrated and in range.
    pub(crate) fn line_text(&self, line: usize, cx: &App) -> Option<String> {
        if self.dormant || self.load_error.is_some() || self.is_loading() {
            return None;
        }
        let rope = self.editor.read(cx).text();
        if line >= rope.lines_len() {
            return None;
        }
        let start = rope.line_start_offset(line);
        let end = rope.line_end_offset(line);
        Some(rope.slice(start..end).to_string())
    }

    /// Update bookmark gutter and scrollbar markers for this file.
    pub(crate) fn set_bookmarks(&mut self, lines: &[usize], cx: &mut Context<Self>) {
        let t = tokens(cx);
        let rope = self.editor.read(cx).text().clone();
        let line_count = rope.lines_len().max(1);
        let total = rope.len();
        let mut marks = Vec::with_capacity(lines.len());
        let mut ruler = Vec::with_capacity(lines.len());
        for &line in lines {
            if line >= line_count {
                continue;
            }
            let start = rope.line_start_offset(line);
            let mut end = rope.line_end_offset(line);
            if end == start {
                end = (end + 1).min(total);
            }
            marks.push(GutterDecoration::new(start..end).with_color(t.blue));
            ruler.push(OverviewRulerDecoration::new(start..end).with_lane(OverviewRulerLane::Center).with_color(t.blue));
        }
        self.bookmark_gutter.set(marks, cx);
        self.bookmark_ruler.set(ruler, cx);
        cx.notify();
    }

    /// `dove::SelectAll`: select all text in the active editor.
    pub(crate) fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.is_loading() {
            return;
        }
        self.editor.update(cx, |editor, cx| editor.select_all(window, cx));
    }

    /// `dove::FindInFile`: open and focus the editor's find bar.
    pub(crate) fn open_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(false, window, cx);
    }

    /// `dove::AcceptInlineSuggestion`: accept the full active inline suggestion.
    pub(crate) fn accept_inline_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.is_loading() || self.view_only {
            return;
        }
        if self.editor.update(cx, |editor, cx| editor.accept_inline_completion(window, cx)) {
            self.on_edit(cx);
        }
    }

    /// `dove::AcceptInlineSuggestionWord`: accept one word of the active inline suggestion.
    pub(crate) fn accept_inline_suggestion_word(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.is_loading() || self.view_only {
            return;
        }
        if self.editor.update(cx, |editor, cx| editor.accept_inline_completion_word(window, cx)) {
            self.on_edit(cx);
        }
    }

    /// `dove::ToggleComments` (and alias `dove::ToggleLineComment`): toggle
    /// line comments, or block comments for a mid-line partial selection.
    pub(crate) fn toggle_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.is_loading() || self.view_only {
            return;
        }
        let language = crate::panes::language_for(&self.path);
        let (text, selection) = {
            let editor = self.editor.read(cx);
            (editor.text().to_string(), editor.selected_range())
        };
        let Some(edit) = comments::toggle_comments_edit(&text, selection, language) else {
            return;
        };
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(edit.replace_range, cx);
            editor.replace(edit.replacement, window, cx);
            editor.set_selected_range(edit.new_selection, cx);
        });
        self.on_edit(cx);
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

    /// Keep the agent's change the cursor is in (Ctrl Y); outside every
    /// change the key goes on to the editor's Redo.
    fn keep_change_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.editor.read(cx).cursor_position().line as usize;
        if self.ai_change_at(line, cx) {
            self.keep_ai_change(cx);
        } else if let Some(ix) = self.agent_changes.at_line(line) {
            self.keep_agent_hunk(ix, window, cx);
        } else {
            cx.propagate();
        }
    }

    /// The quick-fix menu for the problem under the cursor: the language
    /// server's fixes, Fix with AI, Wait for the agent working on the file.
    pub fn open_quick_fix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
        if self.load_error.is_some() || self.rendered {
            return;
        }
        let request = QuickFixRequest {
            editor: self.editor.clone(),
            path: self.path.clone(),
            place: self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.path.to_string_lossy().into_owned()),
            language: language_for(&self.path),
            doc: self.lsp.clone(),
        };
        let agent = self.working_agent(cx);
        let popover = cx.new(|cx| {
            let mut popover = QuickFixPopover::new(request, window, cx);
            popover.offer(agent, cx);
            popover
        });
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &QuickFixEvent, window, cx| match event {
            QuickFixEvent::Dismissed { refocus } => {
                this.quick_fix = None;
                if *refocus {
                    this.editor.update(cx, |editor, cx| editor.focus(window, cx));
                }
                cx.notify();
            }
            QuickFixEvent::FixWithAi { lines, instruction } => this.fix_with_ai(lines.clone(), instruction.clone(), window, cx),
            QuickFixEvent::Wait { agent, line, message } => this.wait_for(agent.clone(), *line, message.clone(), cx),
        });
        self.quick_fix = Some((popover, subscription));
        cx.notify();
    }

    /// The references popover for the symbol at byte `offset`.
    pub fn open_references(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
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
            server: self.lsp.clone(),
        };
        let popover = cx.new(|cx| ReferencesPopover::new(request, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &ReferencesEvent, window, cx| {
            let ReferencesEvent::Dismissed { refocus } = event;
            this.references = None;
            // Back to the rename whose places were listed, else the code.
            if let Some(rename) = this.rename.as_ref().map(|(rename, _)| rename.clone()) {
                rename.update(cx, |rename, cx| rename.focus_input(window, cx));
            } else if *refocus {
                this.editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
            cx.notify();
        });
        self.references = Some((popover, subscription));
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
                        let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(place.path, place.line, place.col, window, cx));
                    });
                }
                Ok(places) => this.open_places(title, empty, Task::ready(Ok(places)), offset, window, cx),
            });
        });
    }

    /// The rename popover for the symbol at the cursor, once the language
    /// server has said what a rename there renames.
    pub fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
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
                    Err(err) => notify(window, cx, NoticeLevel::Error, format!("Can't rename: {}", lsp::error_text(&err))),
                }
            });
        });
    }

    fn open_rename(&mut self, doc: Rc<LspDocument>, rope: input::Rope, target: RenameTarget, window: &mut Window, cx: &mut Context<Self>) {
        let request = RenameRequest { editor: self.editor.clone(), doc, rope, target };
        let popover = cx.new(|cx| RenamePopover::new(request, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &RenameEvent, window, cx| match event {
            RenameEvent::Dismissed { refocus } => {
                this.rename = None;
                if *refocus {
                    this.editor.update(cx, |editor, cx| editor.focus(window, cx));
                }
                cx.notify();
            }
            RenameEvent::Preview { offset } => {
                if let Some(doc) = this.lsp.clone() {
                    let rope = this.editor.read(cx).text().clone();
                    let places = doc.references(&rope, *offset, cx);
                    this.open_places("Rename changes", "Nothing to rename", places, *offset, window, cx);
                }
            }
        });
        self.rename = Some((popover, subscription));
        cx.notify();
    }

    /// Format the file with its language server.
    pub fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
        let Some(doc) = self.server_that(LspDocument::has_formatting, "format documents", window, cx) else {
            return;
        };
        let format = doc.format(crate::shell::indent::indent_of(self, cx), cx);
        self.lsp_request = cx.spawn_in(window, async move |this, cx| {
            if let Err(err) = format.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let text = format!("Could not format {}: {}", this.name, lsp::error_text(&err));
                    notify(window, cx, NoticeLevel::Error, text);
                });
            }
        });
    }

    /// Format the selected lines (the cursor's line without a selection)
    /// with the language server, when it formats parts of files.
    pub fn format_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_hydrated(window, cx);
        let Some(doc) = self.server_that(LspDocument::has_range_formatting, "format a selection", window, cx) else {
            return;
        };
        let range = {
            let editor = self.editor.read(cx);
            let rope = editor.text();
            let selected = editor.selected_range();
            let first = rope.offset_to_point(selected.start).row;
            let last = rope.offset_to_point(selected.end).row;
            rope.line_start_offset(first)..rope.line_end_offset(last)
        };
        let format = doc.format_range(range, crate::shell::indent::indent_of(self, cx), cx);
        self.lsp_request = cx.spawn_in(window, async move |this, cx| {
            if let Err(err) = format.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let text = format!("Could not format the selection in {}: {}", this.name, lsp::error_text(&err));
                    notify(window, cx, NoticeLevel::Error, text);
                });
            }
        });
    }

    /// The file's language server, for the flight sheet's Symbols tab.
    pub(crate) fn language_server(&self) -> Option<Rc<LspDocument>> {
        self.lsp.clone().filter(|_| self.load_error.is_none())
    }

    /// The file's folders and name, then the definition the cursor is in
    /// (`GutterWatcher::spawn`), from the highlighter's syntax tree; at the
    /// right, the purple "Ask about this file" chip.
    fn render_breadcrumb(&self, cx: &mut Context<Self>) -> Div {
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
        let chevron = || Icon::new(IconName::ChevronRight).flex_none().size(px(12.)).text_color(t.text_faint);
        let symbol = (!self.rendered && self.load_error.is_none())
            .then(|| {
                let editor = self.editor.read(cx);
                editor.symbol_at(editor.cursor())
            })
            .flatten();
        let ask = cx.listener(|this, _: &ClickEvent, window, cx| this.send_to_agents(Ask::File, window, cx));
        h_flex()
            .flex_none()
            .h(px(28.))
            .pl(px(16.))
            .pr(px(14.))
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
                    .child(div().when(ix == last, |this| this.text_color(t.text_secondary)).child(part.clone()))
            }))
            .when_some(symbol, |this, symbol| this.child(chevron()).child(div().min_w_0().truncate().text_color(t.text).child(symbol)))
            .child(div().flex_1())
            .when(crate::vim::is_vim_enabled(cx) && !self.rendered && self.load_error.is_none() && !self.view_only, |this| {
                let label = self.vim.mode_pill();
                let accent = match self.vim.mode() {
                    dove_vim::VimMode::Insert => t.status_done,
                    dove_vim::VimMode::Visual | dove_vim::VimMode::VisualLine | dove_vim::VimMode::VisualBlock => t.purple,
                    dove_vim::VimMode::Replace => t.git_modified,
                    dove_vim::VimMode::Normal | dove_vim::VimMode::OperatorPending => t.accent,
                };
                this.child(
                    h_flex()
                        .id("breadcrumb-vim-mode")
                        .flex_none()
                        .mr(px(8.))
                        .px(px(7.))
                        .py(px(1.5))
                        .rounded(px(5.))
                        .bg(crate::theme::with_alpha(accent, 0x22))
                        .border_1()
                        .border_color(crate::theme::with_alpha(accent, 0x4d))
                        .text_size(px(10.5))
                        .text_color(accent)
                        .font_family(t.mono_font.clone())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
            })
            .when(self.load_error.is_none(), |this| {
                this.child(
                    h_flex()
                        .id("ask-about-file")
                        .flex_none()
                        .gap(px(6.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(crate::theme::with_alpha(t.purple, 0x59))
                        .cursor_pointer()
                        .hover(|style| style.bg(crate::theme::with_alpha(t.purple, 0x14)))
                        .text_size(px(11.5))
                        .text_color(t.purple)
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                        .child("Ask about this file")
                        .on_click(ask),
                )
            })
    }
}

/// The breadcrumb for `path`: the folder's name, then each path component.
pub(crate) fn crumbs_for(project: &Project, path: &Path) -> Vec<SharedString> {
    let relative = project.relative(path).unwrap_or_else(|| path.to_string_lossy().into_owned());
    std::iter::once(project.name()).chain(relative.split('/').map(|part| SharedString::from(part.to_owned()))).collect()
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
            if metadata.len() > states::MAX_FILE_BYTES {
                return Err(format!("{} MB is too large to open", metadata.len() / 1024 / 1024).into());
            }
            std::fs::read(path).map_err(|err| SharedString::from(err.to_string()))?
        }
    };
    let text = String::from_utf8(bytes).map_err(|_| SharedString::from(states::NOT_TEXT))?;
    if text.contains("\r\n") { Ok((text.replace("\r\n", "\n"), LineEnding::Crlf)) } else { Ok((text, LineEnding::Lf)) }
}

impl EventEmitter<PanelEvent> for FilePanel {}

impl Focusable for FilePanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.dormant {
            self.focus_handle.clone()
        } else if self.rendered
            && let Some(image) = &self.image
        {
            image.read(cx).focus_handle(cx)
        } else if self.rendered || self.load_error.is_some() || self.is_loading() {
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
        panel_state(PANEL_NAME, &FileState { path: self.path.clone(), rendered: self.rendered })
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
            .child(self.loading_icon(&t).unwrap_or_else(|| file_icon(&self.path, t.text_secondary, &t).size(px(14.)).into_any_element()))
            .child(div().min_w_0().truncate().child(self.name.clone()))
            .when(self.dirty, |this| this.child(div().size(px(6.)).flex_none().rounded_full().bg(t.accent)))
    }

    /// The header meta, as the design orders it: the markdown mode switch,
    /// the language server's status ("● clangd 19", with language, indent,
    /// encoding and line endings in its tooltip) and the "N vs index" chip.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.ensure_hydrated(window, cx);
        let t = tokens(cx);
        let markdown = self.is_markdown();
        let rendered = self.rendered;
        let this = cx.weak_entity();
        let segments = (markdown || self.is_svg()).then(|| {
            let shown = ease(ease_id("file-md-mode", cx.entity_id().as_u64()), if rendered { 0. } else { 1. }, SELECT_EASE, window, cx);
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
        let details: SharedString = format!(
            "{} · {} · UTF-8 · {}",
            language_label(language_for(&self.path)),
            crate::shell::indent::indent_of(self, cx).label(),
            self.line_ending.label()
        )
        .into();
        let lsp_status = self.lsp_status.clone().filter(|_| !rendered && self.load_error.is_none());
        let vim_pill = (crate::vim::is_vim_enabled(cx) && !rendered && self.load_error.is_none()).then(|| {
            let label = self.vim.mode_pill();
            let accent = match self.vim.mode() {
                dove_vim::VimMode::Insert => t.status_done,
                dove_vim::VimMode::Visual | dove_vim::VimMode::VisualLine | dove_vim::VimMode::VisualBlock => t.purple,
                dove_vim::VimMode::Replace => t.git_modified,
                dove_vim::VimMode::Normal | dove_vim::VimMode::OperatorPending => t.accent,
            };
            h_flex()
                .id("file-vim-mode")
                .flex_none()
                .px(px(8.))
                .py(px(2.))
                .rounded(px(20.))
                .bg(accent.opacity(0.14))
                .text_color(accent)
                .font_family(t.mono_font.clone())
                .font_weight(FontWeight::SEMIBOLD)
                .child(label)
        });
        Some(
            h_flex()
                .gap(px(8.))
                .text_size(t.status_size)
                .text_color(t.text_muted)
                .children(vim_pill)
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_hydrated(window, cx);
        // An agent started or stopped working on its lines here: the note
        // under them and the suggestions follow.
        let at_work = self.agent_at_work(cx);
        if self.sync_editing_lines_with(at_work.as_ref().map(|at| &at.agent), cx) {
            self.sync_typing(cx);
        }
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
        // The Search tab's Replace preview takes the code's place in the
        // front file.
        let replace_preview = crate::panes::sidebar::replace::preview_in(&self.deps.workspace, cx.entity_id(), cx);
        let body = if let Some(preview) = replace_preview {
            preview.into_any_element()
        } else if self.rendered
            && let Some(image) = &self.image
        {
            image.clone().into_any_element()
        } else if let Some(state) = self.render_state(cx) {
            state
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
            let base_dir = self.path.parent().map(Path::to_path_buf);
            let mut text_view = crate::markdown_links::wire(
                TextView::new(view).px(px(20.)).py(px(16.)).scrollable(true).selectable(true),
                base_dir.clone(),
                Some(self.deps.workspace.clone()),
            );
            if !crate::remote::fs::is_ssh_path(&self.path)
                && let Some(base_dir) = base_dir
            {
                text_view = text_view.image_source(move |uri| markdown_images::resolve_image_source(&base_dir, uri));
            }
            div()
                .id("file-rendered")
                .track_focus(&self.focus_handle)
                .size_full()
                .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if this.rendered_toolbar_bounds.get().is_some_and(|bounds| bounds.contains(&event.position)) {
                        return;
                    }
                    match event.button {
                        MouseButton::Left => {
                            this.rendered_selection_press = Some(event.position);
                            if this.rendered_selection_popup.take().is_some() {
                                cx.notify();
                            }
                        }
                        MouseButton::Right => {
                            let _ = gpui_kit::base::TextSelection::selected_text(window, cx);
                            let selected =
                                this.rendered_view.as_ref().map(|rv| rv.read(cx).selected_text().trim().to_string()).unwrap_or_default();
                            let (selected, lines) = if !selected.is_empty() {
                                (selected, this.rendered_selected_lines(cx))
                            } else if let Some(popup) = &this.rendered_selection_popup {
                                (popup.text.clone(), popup.lines)
                            } else {
                                (String::new(), None)
                            };
                            if !selected.is_empty() {
                                this.rendered_selection_popup = None;
                                this.rendered_selection_press = None;
                                cx.stop_propagation();
                                this.open_rendered_selection_menu(selected, lines, event.position, window, cx);
                            }
                        }
                        _ => {}
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseUpEvent, window, cx| {
                        this.finish_rendered_selection_gesture(event.position, window, cx);
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseUpEvent, window, cx| {
                        this.finish_rendered_selection_gesture(event.position, window, cx);
                    }),
                )
                .child(text_view)
                .into_any_element()
        } else {
            // The gutter, the code and the scrollbar are laid out by
            // `gutter::install` from the editor's left and right edges.
            div()
                .track_focus(&self.focus_handle)
                .size_full()
                .relative()
                // A right press on the line numbers opens their menu, ahead
                // of the editor's own and the debug lane's.
                .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if event.button != MouseButton::Right {
                        return;
                    }
                    if let Some(line) = this.gutter_line_at(event.position, cx) {
                        cx.stop_propagation();
                        // On a line with a breakpoint: the breakpoint's own
                        // menu (the Run view's debugger design).
                        let host: AnyWeakEntity = cx.weak_entity().into();
                        if !this.debug.breakpoint_menu(&this.path.clone(), line as u32 + 1, event.position, host, window, cx) {
                            this.open_line_menu(line, event.position, window, cx);
                        }
                        cx.notify();
                    }
                }))
                .child(
                    Editor::new(&self.editor)
                        .bordered(false)
                        .aria_label(self.file_name())
                        .readonly(self.view_only)
                        .xsmall()
                        .line_height(t.editor_line_height)
                        .font_features(t.code_features())
                        .h_full()
                        .context_menu({
                            let this = cx.weak_entity();
                            move |menu, window, cx| {
                                let position = window.mouse_position();
                                let _ = this.update(cx, |this, cx| this.open_context_menu(position, window, cx));
                                // The drawn menu shows instead.
                                menu
                            }
                        }),
                )
                .children(self.minimap.render(&self.editor, cx))
                .into_any_element()
        };

        let bounds = self.bounds.clone();
        self.rendered_toolbar_bounds.set(None);
        let toolbar = self.render_selection_toolbar(window, cx);
        let peek = self.render_peek(cx);
        let vim_enabled = crate::vim::is_vim_enabled(cx);
        if self.vim_synced_enabled != vim_enabled {
            self.vim_synced_enabled = vim_enabled;
            self.vim.sync_editor(vim_enabled, &self.editor, cx);
        }
        let vim_active = vim_enabled && !self.rendered && self.load_error.is_none() && !self.view_only;
        let mut gpui_ctx = self.vim.key_context("DoveFile Editor", vim_active);
        {
            let editor_state = self.editor.read(cx);
            if self.menu.is_some() || self.quick_fix.is_some() || self.rename.is_some() || editor_state.completion_menu_state().open {
                gpui_ctx.add("menu");
            }
            if editor_state.has_inline_completion() {
                gpui_ctx.add("inline_suggestion");
            }
        }
        v_flex()
            .key_context(gpui_ctx)
            .size_full()
            .relative()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                if this.rendered_selection_popup.take().is_some() {
                    cx.notify();
                }
            }))
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if this.rendered_toolbar_bounds.get().is_some_and(|bounds| bounds.contains(&event.position)) {
                    return;
                }
                if event.button == MouseButton::Left && this.rendered_selection_popup.take().is_some() {
                    cx.notify();
                }
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && !event.keystroke.modifiers.modified()
                    && (this.rendered_selection_popup.take().is_some() || (this.focus_handle.is_focused(window) && this.close_explain(cx)))
                {
                    gpui_kit::base::TextSelection::clear(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .when(vim_active, |this| this.capture_key_down(cx.listener(Self::vim_key_down)))
            .child(canvas(move |pane, _, _| bounds.set(pane), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            // Keeps the gutter's square fill off the pane's rounded bottom
            // corner.
            .pb(px(4.))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| this.blame_pointer_moved(event.position, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::ToggleBlame, _, cx| this.toggle_blame(cx)))
            .on_action(cx.listener(|this, _: &crate::actions::ShowFileHistory, _, cx| this.open_file_history(cx)))
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| this.save(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::RevertFile, window, cx| this.revert(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::ReloadFromDisk, window, cx| this.reload_from_disk(window, cx)))
            .on_action(cx.listener(|this, _: &CloseFile, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(false, cx)))
            .on_action(cx.listener(|this, _: &CopyRelativePath, _, cx| this.copy_path(true, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::CopyFileLocation, window, cx| this.copy_file_location(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::SelectAll, window, cx| this.select_all(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::FindInFile, window, cx| this.open_find(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &crate::actions::AcceptInlineSuggestion, window, cx| this.accept_inline_suggestion(window, cx)),
            )
            .on_action(cx.listener(|this, _: &crate::actions::AcceptInlineSuggestionWord, window, cx| {
                this.accept_inline_suggestion_word(window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::actions::StageHunk, window, cx| this.stage_hunk(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::ResetHunk, window, cx| this.reset_hunk(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::PreviewHunk, window, cx| this.toggle_preview_hunk(window, cx)))
            .on_action(cx.listener(|this, _: &RevealInFiles, window, cx| this.reveal_in_files(window, cx)))
            .on_action(cx.listener(|this, _: &OpenTerminalHere, window, cx| this.open_terminal_here(window, cx)))
            .on_action(cx.listener(|this, _: &AskAgentAboutSelection, window, cx| this.send_to_agents(Ask::AboutCode, window, cx)))
            .on_action(cx.listener(|this, _: &FormatDocument, window, cx| this.format(window, cx)))
            .on_action(cx.listener(|this, _: &FormatSelection, window, cx| this.format_selection(window, cx)))
            .on_action(cx.listener(|this, _: &KeepChanges, window, cx| this.keep_change_at_cursor(window, cx)))
            .on_action(cx.listener(|this, _: &QuickFix, window, cx| this.open_quick_fix(window, cx)))
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| {
                let offset = this.editor.read(cx).cursor();
                this.open_references(offset, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToTypeDefinition, window, cx| this.go_to(Goto::TypeDefinition, window, cx)))
            .on_action(cx.listener(|this, _: &GoToImplementation, window, cx| this.go_to(Goto::Implementation, window, cx)))
            .on_action(cx.listener(|this, _: &RenameSymbol, window, cx| this.start_rename(window, cx)))
            .on_action(cx.listener(|this, _: &input::Search, window, cx| this.open_find(false, window, cx)))
            .on_action(cx.listener(|this, _: &input::Replace, window, cx| this.open_find(true, window, cx)))
            // Escape closes signature help and the peek window on its way to
            // the editor.
            .capture_action(cx.listener(|this, _: &input::Escape, _, cx| {
                if let Some(help) = &this.signature_help {
                    help.update(cx, |help, cx| help.dismiss(cx));
                }
                if this.close_peek(cx)
                    || this.close_blame_popovers(cx)
                    || this.close_explain(cx)
                    || this.close_preview_hunk(cx)
                    || this.dismiss_next_edit(cx)
                {
                    cx.stop_propagation();
                }
            }))
            // An Escape the editor left (no extra cursors, suggestion or menu
            // to dismiss) closes the find bar, as in code editors.
            .on_action(cx.listener(|this, _: &input::Escape, window, cx| {
                if this.find_open {
                    this.close_find(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            // Tab jumps to the next edit, or makes it, ahead of the editor's
            // indent; a suggestion or the completion menu keeps Tab.
            .capture_action(cx.listener(|this, _: &input::IndentInline, window, cx| {
                if this.tab_next_edit(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &AddToChat, window, cx| this.send_to_agents(Ask::AddToChat, window, cx)))
            .on_action(cx.listener(|this, _: &PeekDefinition, window, cx| this.peek(peek::Peek::Definition, window, cx)))
            .on_action(cx.listener(|this, _: &PeekReferences, window, cx| this.peek(peek::Peek::References, window, cx)))
            .on_action(cx.listener(|this, _: &PeekImplementations, window, cx| this.peek(peek::Peek::Implementations, window, cx)))
            .on_action(cx.listener(|this, _: &ChangeAllOccurrences, _, cx| this.select_all_occurrences(cx)))
            .on_action(cx.listener(|this, _: &AddNextOccurrence, _, cx| this.add_next_occurrence(cx)))
            .on_action(cx.listener(|this, _: &crate::actions::ToggleComments, window, cx| this.toggle_comments(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleLineComment, window, cx| this.toggle_comments(window, cx)))
            .on_action(cx.listener(|this, _: &FoldHere, _, cx| {
                let line = this.editor.read(cx).cursor_position().line as usize;
                this.editor.update(cx, |editor, cx| editor.toggle_fold_around(line, cx));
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
            // A file that is loading, isn't text or can't be read shows no
            // breadcrumb.
            .when(!self.is_loading() && (self.load_error.is_none() || self.image.is_some()), |this| this.child(self.render_breadcrumb(cx)))
            .children(self.render_blame_bar(cx))
            .children(self.render_disk_banner(cx))
            .children(crate::pages::settings::json::banner(&self.path, cx))
            .children(crate::pages::flows::file_banner(&self.path, cx))
            .children(server_bar)
            // The code starts 2px under the breadcrumb.
            .child(div().flex_1().min_h_0().pt(px(2.)).child(body))
            .children(self.render_selection_gutter(window, cx))
            .children(self.render_menu_line_dot(cx))
            // The Worker's caret is part of the code: popovers cover it.
            .children(self.render_agent_caret(at_work, cx))
            .children(self.render_ai_chips(cx))
            .children(self.render_next_place(cx))
            .when_some(self.quick_fix.as_ref(), |this, (popover, _)| this.child(quick_fix::overlay(popover, cx)))
            .when_some(self.references.as_ref(), |this, (popover, _)| this.child(references::overlay(popover, cx)))
            .when_some(self.rename.as_ref(), |this, (popover, _)| this.child(rename::overlay(popover, cx)))
            .children(peek)
            .children(self.render_inline_prompt())
            .on_action(cx.listener(|this, _: &ChangeLines, window, cx| this.open_inline_prompt(window, cx)))
            .children(toolbar)
            .children(self.render_lightbulb(cx))
            .children(self.render_find(window, cx))
            .children(crate::panes::sidebar::replace::card_in(&self.deps.workspace, cx.entity_id(), cx))
            .children(crate::panes::sidebar::replace::after_in(&self.deps.workspace, cx.entity_id(), cx))
            .children(self.render_blame_overlays(cx))
            .when_some(self.menu.as_ref(), |this, (menu, _)| this.child(crate::kit::menu_overlay(menu, cx)))
            .when(!self.rendered && self.load_error.is_none(), |this| {
                // No hover card over an open right-click menu.
                this.when(self.menu.is_none(), |this| this.children(self.hover_card.clone())).children(self.signature_help.clone())
            })
            .when(!self.rendered && self.load_error.is_none(), |this| {
                this.relative()
                    .children(debugger::toolbar::for_file_pane(&self.path, cx.entity_id(), &self.deps.workspace, cx))
                    .children(self.debug.overlay(cx))
            })
    }
}

/// Where to jump once a large file finishes loading asynchronously.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingTarget {
    Place { line: u32, col: u32, focus: bool },
    Range { start_line: u32, end_line: u32 },
}

/// Unfold, select (with caret at the start), and frame 1-based inclusive
/// lines `start_line..=end_line` in `editor`.
fn select_and_frame_editor_range(editor: Entity<EditorState>, start_line: u32, end_line: u32, window: &mut Window, cx: &mut App) {
    let target = editor.update(cx, |editor, cx| {
        let (start_row, end_row, range) = line_range_offsets(editor.text(), start_line, end_line)?;
        editor.unfold_at(input::Position::new(start_row as u32, 0), cx);
        if end_row != start_row {
            editor.unfold_at(input::Position::new(end_row as u32, 0), cx);
        }
        editor.focus(window, cx);
        // Put the active caret at the start of the range so layout_cursors
        // keeps the opening line in view even when a read spans more lines
        // than the editor viewport.
        editor.set_selected_range_with_direction(range, true, cx);
        Some((start_row, end_row, editor.selected_range()))
    });
    if let Some((start_row, end_row, selected)) = target {
        // A newly opened pane has not been laid out yet, so wait until
        // `line_height()`, viewport bounds, and soft-wrap rows are known
        // before framing.
        frame_range_once_laid_out(editor, start_row, end_row, selected, 6, window, cx);
    }
}

/// Target scroll top (px) for 0-based `start_row..=end_row` using the editor's
/// display map so soft-wrapped lines, folds, and inline gaps are accounted for.
fn editor_range_scroll_top(editor: &EditorState, start_row: usize, end_row: usize) -> Option<f32> {
    let line_height = editor.line_height()?;
    let (_, bounds) = editor.scroll_geometry();
    let viewport_width = f32::from(bounds.size.width);
    let viewport_height = f32::from(bounds.size.height);
    let lh = f32::from(line_height);
    if viewport_width <= 0. || viewport_height <= 0. || lh <= 0. {
        return None;
    }
    let start_y = f32::from(editor.y_of_buffer_line(start_row as f32, line_height));
    let end_y = f32::from(editor.y_of_buffer_line(end_row.saturating_add(1) as f32, line_height));
    Some(range_scroll_top(start_y, end_y, lh, viewport_height))
}

/// Scroll `editor` to frame 0-based `start_row..=end_row` once its first
/// layout has populated `line_height()`, viewport bounds, and wrap rows.
fn frame_range_once_laid_out(
    editor: Entity<EditorState>,
    start_row: usize,
    end_row: usize,
    expected_selection: std::ops::Range<usize>,
    attempts: u8,
    window: &mut Window,
    cx: &mut App,
) {
    let applied = editor.update(cx, |editor, cx| {
        if editor.selected_range() != expected_selection {
            return Err(());
        }
        let Some(top) = editor_range_scroll_top(editor, start_row, end_row) else {
            return Ok(None);
        };
        editor.set_scroll_offset(point(px(0.), px(-top)), cx);
        Ok(Some(top))
    });
    match applied {
        Err(()) => {}
        Ok(Some(applied_top)) => {
            // Re-check once after the next frame in case a background tab or
            // rendered-markdown toggle just laid out at a different wrap width.
            window.on_next_frame(move |_, cx| {
                editor.update(cx, |editor, cx| {
                    if editor.selected_range() != expected_selection {
                        return;
                    }
                    if let Some(top) = editor_range_scroll_top(editor, start_row, end_row)
                        && (top - applied_top).abs() > 0.5
                    {
                        editor.set_scroll_offset(point(px(0.), px(-top)), cx);
                    }
                });
            });
        }
        Ok(None) if attempts > 0 => {
            window.on_next_frame(move |window, cx| {
                frame_range_once_laid_out(editor, start_row, end_row, expected_selection, attempts - 1, window, cx);
            });
        }
        Ok(None) => {}
    }
}

/// Clamp 1-based inclusive `start_line..=end_line` to 0-based rows and a
/// byte selection range in `rope`.
///
/// Selects from the start of `start_row` through the end of `end_row`
/// (including `end_row`'s line break when another line follows so Dove's
/// whole-line selection paints a uniform full-width band across every line in
/// the range, while `ask::lines_of` and the gutter band still report
/// `start_line..=end_line`).
pub(crate) fn line_range_offsets(rope: &input::Rope, start_line: u32, end_line: u32) -> Option<(usize, usize, std::ops::Range<usize>)> {
    let lines = rope.lines_len();
    if lines == 0 || start_line == 0 {
        return None;
    }
    let max_row = lines.saturating_sub(1);
    let start_row = (start_line.saturating_sub(1) as usize).min(max_row);
    let end_row = (end_line.max(start_line).saturating_sub(1) as usize).max(start_row).min(max_row);
    let start_offset = rope.line_start_offset(start_row);
    let end_offset = if end_row + 1 < lines { rope.line_start_offset(end_row + 1) } else { rope.line_end_offset(end_row) };
    Some((start_row, end_row, start_offset..end_offset.max(start_offset)))
}

/// Target non-negative scroll top (px) that frames a visual content-y span
/// `start_y..end_y` inside a viewport `viewport_height` px tall with
/// `line_height` px rows.
///
/// Ranges that fit in the viewport are centered with breathing room above and
/// below; taller ranges start near the top with ~3 lines of context above so
/// the opening lines and the selection toolbar stay in view.
pub(crate) fn range_scroll_top(start_y: f32, end_y: f32, line_height: f32, viewport_height: f32) -> f32 {
    if !start_y.is_finite()
        || !end_y.is_finite()
        || !line_height.is_finite()
        || !viewport_height.is_finite()
        || line_height <= 0.
        || viewport_height <= 0.
    {
        return 0.;
    }
    let start_y = start_y.max(0.);
    let span_height = (end_y - start_y).max(line_height);
    let context = (3. * line_height).min(viewport_height * 0.2);
    if span_height + context * 2. <= viewport_height {
        let center_y = start_y + span_height * 0.5;
        (center_y - viewport_height * 0.5).max(0.)
    } else {
        (start_y - context).max(0.)
    }
}

/// Compute the pre-edit 0-based line index where lines were inserted or
/// deleted, given the post-edit cursor line and `line_delta`.
///
/// For insertions (`line_delta > 0`), the cursor has already advanced by
/// `line_delta` lines (e.g. pressing Enter at col 0 or pasting multiple lines),
/// so subtracting `line_delta` recovers the pre-edit insertion line.
fn bookmark_edit_line(cursor_line: usize, line_delta: isize) -> usize {
    if line_delta > 0 { cursor_line.saturating_sub(line_delta as usize) } else { cursor_line }
}

#[cfg(test)]
mod range_tests {
    use super::*;
    use core::prelude::v1::test;

    struct EditorHost {
        editor: Entity<EditorState>,
    }

    impl Render for EditorHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(Editor::new(&self.editor).bordered(false).h_full())
        }
    }

    #[test]
    fn line_range_offsets_selects_full_lines_and_handles_blank_end_lines() {
        let rope = input::Rope::from("one\ntwo\n\nfour");
        let (s, e, range) = line_range_offsets(&rope, 1, 2).unwrap();
        assert_eq!((s, e), (0, 1));
        assert_eq!(rope.slice(range.clone()).to_string(), "one\ntwo\n");
        let start_pt = rope.offset_to_point(range.start);
        let end_pt = rope.offset_to_point(range.end);
        assert_eq!(ask::lines_of(start_pt.row, end_pt.row, end_pt.column), (1, 2));

        // Ending on a blank line (line 3) includes its newline so lines_of reports (2, 3).
        let (s, e, range) = line_range_offsets(&rope, 2, 3).unwrap();
        assert_eq!((s, e), (1, 2));
        let start_pt = rope.offset_to_point(range.start);
        let end_pt = rope.offset_to_point(range.end);
        assert_eq!(ask::lines_of(start_pt.row, end_pt.row, end_pt.column), (2, 3));

        // Out-of-bounds end line clamps to the last line; inverted end clamps to start.
        let (s, e, range) = line_range_offsets(&rope, 4, 99).unwrap();
        assert_eq!((s, e), (3, 3));
        assert_eq!(rope.slice(range).to_string(), "four");
        let (s, e, range) = line_range_offsets(&rope, 2, 1).unwrap();
        assert_eq!((s, e), (1, 1));
        assert_eq!(rope.slice(range.clone()).to_string(), "two\n");
        let start_pt = rope.offset_to_point(range.start);
        let end_pt = rope.offset_to_point(range.end);
        assert_eq!(ask::lines_of(start_pt.row, end_pt.row, end_pt.column), (2, 2));
        assert_eq!(line_range_offsets(&rope, 0, 2), None);
    }

    #[test]
    fn range_scroll_top_centers_short_ranges_and_pins_tall_ranges_with_context() {
        // 35-row span (y 2380..3080) in a 60-row viewport (line height 20, viewport 1200):
        // fits with 3-line context on each side -> centered at 2730 -> top at 2130.
        assert_eq!(range_scroll_top(119. * 20., 154. * 20., 20., 1200.), 2130.);

        // 100-row span (y 2380..4380) taller than 60-row viewport -> top is 3 lines above start_y.
        assert_eq!(range_scroll_top(119. * 20., 219. * 20., 20., 1200.), 116. * 20.);

        // Wrapped lines above shift start_y down; scroll top follows visual y rather than buffer row.
        assert_eq!(range_scroll_top(500. * 20., 560. * 20., 20., 600.), 497. * 20.);

        // Range near start of file never scrolls negative.
        assert_eq!(range_scroll_top(1. * 20., 6. * 20., 20., 1200.), 0.);
        assert_eq!(range_scroll_top(0., 101. * 20., 20., 1200.), 0.);
    }

    #[test]
    fn select_and_frame_editor_range_scrolls_to_target_in_soft_wrapped_file() {
        let mut text = String::new();
        for i in 1..=500 {
            // Long enough to wrap onto multiple visual rows in a narrow viewport.
            text.push_str(&format!(
                "int line_{i:04} = check(copy_page({i}, PAGE_READWRITE) && executable_copy[marker_index] == 0x11223344 && query_view(views[2], copy_size));\n"
            ));
        }

        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(420.), px(320.))))),
                ..WindowOptions::default()
            };
            cx.open_window(options, |window, cx| {
                let editor =
                    cx.new(|cx| EditorState::new(window, cx).language("cpp").line_number(true).soft_wrap(true).default_value(text.clone()));
                cx.new(|_| EditorHost { editor })
            })
            .expect("the test platform opens windows")
        });

        let editor = cx.update(|cx| window.read(cx).expect("window open").editor.clone());

        // First draw populates layout and soft-wrap rows.
        cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    select_and_frame_editor_range(editor.clone(), 420, 460, window, cx);
                })
                .expect("window open");
        });
        cx.run_until_parked();
        cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                })
                .expect("window open");
        });
        cx.run_until_parked();
        cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                })
                .expect("window open");
        });

        cx.update(|cx| {
            let state = editor.read(cx);
            let lh = state.line_height().expect("editor laid out");
            let unwrapped_y = f32::from(lh) * 419.;
            let wrapped_y = f32::from(state.y_of_buffer_line(419., lh));
            assert!(
                wrapped_y > unwrapped_y + f32::from(lh) * 100.,
                "test fixture should wrap substantially above line 420 (wrapped_y={wrapped_y}, unwrapped_y={unwrapped_y})"
            );

            let (_, _, expected_range) = line_range_offsets(state.text(), 420, 460).unwrap();
            assert_eq!(state.selected_range(), expected_range);

            let visible = state.visible_row_range().expect("visible rows after draw");
            assert!(
                visible.contains(&419),
                "expected 0-based start row 419 (line 420) to be visible in {visible:?} after framing soft-wrapped file"
            );
        });
    }

    #[test]
    fn select_and_frame_editor_range_waits_for_first_layout_in_newly_opened_wrapped_file() {
        let mut text = String::new();
        for i in 1..=500 {
            text.push_str(&format!(
                "int line_{i:04} = check(copy_page({i}, PAGE_READWRITE) && executable_copy[marker_index] == 0x11223344 && query_view(views[2], copy_size));\n"
            ));
        }

        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(420.), px(320.))))),
                ..WindowOptions::default()
            };
            cx.open_window(options, |window, cx| {
                let editor =
                    cx.new(|cx| EditorState::new(window, cx).language("cpp").line_number(true).soft_wrap(true).default_value(text.clone()));
                // Called before the first frame lays out `editor` (same timing as opening a new tab).
                select_and_frame_editor_range(editor.clone(), 420, 460, window, cx);
                cx.new(|_| EditorHost { editor })
            })
            .expect("the test platform opens windows")
        });

        cx.run_until_parked();
        for _ in 0..3 {
            cx.update(|cx| {
                AnyWindowHandle::from(window)
                    .update(cx, |_, window, cx| {
                        window.draw(cx).clear(cx);
                    })
                    .expect("window open");
            });
            cx.run_until_parked();
        }

        cx.update(|cx| {
            let editor = window.read(cx).expect("window open").editor.clone();
            let state = editor.read(cx);
            let (_, _, expected_range) = line_range_offsets(state.text(), 420, 460).unwrap();
            assert_eq!(state.selected_range(), expected_range);
            let visible = state.visible_row_range().expect("visible rows after layout");
            assert!(
                visible.contains(&419),
                "expected newly opened soft-wrapped file to frame 0-based start row 419 (line 420) in {visible:?}"
            );
        });
    }

    #[test]
    fn restored_file_tab_stays_dormant_until_hydrated_and_markdown_view_is_lazy() {
        let dir = std::env::temp_dir().join(format!("dove-lazy-file-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let md_path = dir.join("README.md");
        std::fs::write(&md_path, "# Hello\n\nBody text\n").unwrap();

        let cx = gpui_test::TestAppContext::single();
        let (panel, win) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::AgentStore::init(cx);
            let project = cx.new(|cx| crate::project::Project::new(dir.clone(), cx));
            let deps = PaneDeps { project, workspace: WeakEntity::new_invalid() };
            // Keep the restored panel outside the active render tree (like an
            // inactive tab in a TabGroup) so opening the window does not draw it.
            let win = cx.open_window(gpui::WindowOptions::default(), |_, cx| cx.new(|_| gpui::Empty)).unwrap();
            let panel = win.update(cx, |_, window, cx| cx.new(|cx| FilePanel::restored(deps, md_path.clone(), false, window, cx))).unwrap();
            (panel, win)
        });

        cx.update(|cx| {
            let file = panel.read(cx);
            assert!(file.is_dormant(), "restored tab must start dormant");
            assert_eq!(file.editor.read(cx).text().len(), 0, "dormant tab must not read file contents");
            assert!(file.hover_card.is_none(), "dormant tab must not allocate hover card");
            assert!(file.rendered_view.is_none(), "dormant tab must not build markdown view");
            assert!(file.is_markdown(), "dormant markdown tab still reports is_markdown");
            assert_eq!(file.tab_name(cx).as_deref(), Some("README.md"));
            let dumped = file.dump(cx);
            let state: crate::panes::FileState = match dumped.info {
                gpui_kit::component::dock::PanelInfo::Panel(v) => serde_json::from_value(v).unwrap(),
                _ => panic!("expected panel info"),
            };
            assert_eq!(state.path, md_path);
            assert!(!state.rendered);
        });

        // Hydrating in source mode reads the file but still defers markdown TextViewState.
        cx.update(|cx| {
            win.update(cx, |_, window, cx| {
                panel.update(cx, |panel, cx| {
                    panel.ensure_hydrated(window, cx);
                    assert!(!panel.is_dormant());
                    assert_eq!(panel.editor.read(cx).text().to_string(), "# Hello\n\nBody text\n");
                    assert!(panel.rendered_view.is_none(), "source mode must not eagerly build markdown preview");
                    panel.set_rendered(true, window, cx);
                    assert!(panel.rendered_view.is_some(), "switching to rendered mode builds markdown preview lazily");
                });
            })
            .unwrap();
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bookmark_edit_line_handles_multiline_paste_and_enter_at_col_0() {
        use crate::bookmarks::{Bookmark, BookmarkStore};

        let path = PathBuf::from("/proj/lib.rs");

        // Multi-line paste of 4 lines at line 2 leaves post-edit cursor on line 6;
        // a bookmark at line 5 must shift to line 9.
        let mut store = BookmarkStore::from_bookmarks(vec![Bookmark { path: path.clone(), line: 5, label: None }]);
        let edit_line = bookmark_edit_line(6, 4);
        assert_eq!(edit_line, 2);
        assert!(store.adjust_for_edit(&path, edit_line, 4));
        assert_eq!(store.lines_for_file(&path), vec![9]);

        // Pressing Enter at col 0 on bookmarked line 5 leaves cursor on line 6 (`line_delta = +1`);
        // the original text moved to line 6, so the bookmark must move to line 6 too.
        let mut store = BookmarkStore::from_bookmarks(vec![Bookmark { path: path.clone(), line: 5, label: None }]);
        let edit_line = bookmark_edit_line(6, 1);
        assert_eq!(edit_line, 5);
        assert!(store.adjust_for_edit(&path, edit_line, 1));
        assert_eq!(store.lines_for_file(&path), vec![6]);

        // Deleting 2 lines at line 3 leaves cursor on line 3 (`line_delta = -2`);
        // a bookmark on line 7 shifts up to line 5.
        let mut store = BookmarkStore::from_bookmarks(vec![Bookmark { path: path.clone(), line: 7, label: None }]);
        let edit_line = bookmark_edit_line(3, -2);
        assert_eq!(edit_line, 3);
        assert!(store.adjust_for_edit(&path, edit_line, -2));
        assert_eq!(store.lines_for_file(&path), vec![5]);
    }
}
