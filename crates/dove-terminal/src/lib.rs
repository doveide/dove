//! Terminal emulator view for dove.
//!
//! [`TerminalView`] owns a PTY (ConPTY on Windows, a Unix pty elsewhere) running
//! the user's shell, or attaches to a byte stream whose PTY lives elsewhere
//! (dove's persistence daemon), an [`alacritty_terminal::Term`] that parses its
//! output into a grid, and renders that grid with GPUI: colors, cursor,
//! selection, scrollback, keyboard input and resize propagation.

mod colors;
mod keys;

use std::{
    borrow::Cow,
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use alacritty_terminal::{
    Term,
    event::{Event as AlacEvent, EventListener, WindowSize},
    event_loop::{EventLoop, Msg, Notifier},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as AlacPoint, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{Config, TermMode, cell::Flags},
    tty,
    vte::ansi::{ClearMode, Handler as _},
    vte::ansi::{CursorShape, CursorStyle, Processor},
};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, ContentMask, Context, Entity, EventEmitter, FocusHandle, Focusable, Font,
    FontStyle, FontWeight, Hsla, InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, NoAction, ParentElement, Pixels, Point, Render, ScrollEvent, SharedString, StatefulInteractiveElement as _,
    StrikethroughStyle, Styled, Task, TextAlign, TextRun, UnderlineStyle, Window, canvas, div, fill, font, outline, point,
    prelude::FluentBuilder as _, px, size,
};
use gpui_kit::component::input;

pub use colors::TerminalPalette;

/// Key context of a [`TerminalView`].
pub const KEY_CONTEXT: &str = "Terminal";

/// Bind the terminal's clipboard shortcuts. Call once at startup, after the
/// UI kit's own bindings.
///
/// Copy and Paste are the UI kit's actions, so the Edit menu reaches a
/// focused terminal too. Every platform gets Ctrl+Shift+C / Ctrl+Shift+V and
/// Shift+Insert; macOS adds Cmd+C / Cmd+V, bound last so its menu shows them.
/// On Windows Ctrl+V pastes and Ctrl+C copies when something is selected
/// (as Windows Terminal and VS Code do; [`TerminalView`]'s key handler does
/// that), else it is the shell's interrupt; on Linux both stay the shell's
/// (quoted insert, interrupt). The kit's app-wide Ctrl+C copy is switched
/// off here.
pub fn init(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The terminal's copy and paste keys ([`init`]).
fn bindings() -> Vec<KeyBinding> {
    let context = Some(KEY_CONTEXT);
    let mut bindings = vec![
        KeyBinding::new("ctrl-shift-c", input::Copy, context),
        KeyBinding::new("ctrl-shift-v", input::Paste, context),
        KeyBinding::new("shift-insert", input::Paste, context),
    ];
    if cfg!(target_os = "macos") {
        bindings.extend([KeyBinding::new("cmd-c", input::Copy, context), KeyBinding::new("cmd-v", input::Paste, context)]);
    } else if cfg!(windows) {
        bindings.extend([KeyBinding::new("ctrl-c", NoAction, context), KeyBinding::new("ctrl-v", input::Paste, context)]);
    } else {
        bindings.extend([KeyBinding::new("ctrl-c", NoAction, context), KeyBinding::new("ctrl-v", NoAction, context)]);
    }
    bindings
}

/// How long a new size must hold before the grid and the shell take it.
/// Dragging a divider, collapsing a pane or a layout change passes through
/// sizes (some a few columns wide) that make the shell rewrap its prompt for
/// nothing, and Windows PowerShell loses a prompt it rewraps.
const RESIZE_SETTLE: std::time::Duration = std::time::Duration::from_millis(150);

/// Horizontal space between the grid and the edges of the view (design: 16).
const PADDING_X: Pixels = px(16.);
/// Vertical space between the grid and the edges of the view (design: 6).
const PADDING_Y: Pixels = px(6.);
/// Corner radius of the block and hollow cursors.
const CURSOR_RADIUS: Pixels = px(2.);
/// Scrollback kept per terminal.
const SCROLLBACK_LINES: usize = 10_000;

/// How long to wait after `BRACKETED_PASTE` turns on for prompt output to
/// settle before typing a queued unrun command.
const UNRUN_BRACKETED_SETTLE: std::time::Duration = std::time::Duration::from_millis(80);
/// Hard cap after `BRACKETED_PASTE` appears so continuous output never stalls
/// a queued unrun command.
const UNRUN_BRACKETED_MAX: std::time::Duration = std::time::Duration::from_millis(400);
/// Quiet-output settle time for shells that never enable `BRACKETED_PASTE`
/// (e.g. `/bin/sh`, `dash`, macOS `/bin/bash` 3.2, `cmd.exe`).
const UNRUN_PLAIN_SETTLE: std::time::Duration = std::time::Duration::from_millis(450);
/// Hard cap after first output for shells without `BRACKETED_PASTE`.
const UNRUN_PLAIN_MAX: std::time::Duration = std::time::Duration::from_millis(2_500);
/// Safety fallback if a shell never prints any visible output after spawning.
const UNRUN_SILENT_MAX: std::time::Duration = std::time::Duration::from_secs(6);

/// Format `text` for pasting into a terminal: normalize line endings to `\r`
/// (the carriage return interactive line editors expect) and wrap in bracketed
/// paste (`CSI 200 ~` … `CSI 201 ~`, stripping embedded ESC bytes) when
/// `bracketed` is true.
pub fn format_paste(text: &str, bracketed: bool) -> String {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed { format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")) } else { text }
}

/// Format `command` to be typed into a terminal prompt without running it.
///
/// Trailing line breaks are removed so the final line is never submitted.
/// Single-line commands are sent plain (with ESC bytes stripped). Multiline
/// commands use bracketed paste with `\r` line breaks when the shell has
/// enabled `BRACKETED_PASTE`, or a shell-appropriate single-line `eval`
/// fallback when bracketed paste is unavailable so embedded newlines cannot
/// prematurely execute earlier lines.
pub fn format_unrun_command(command: &str, bracketed: bool, shell_name: &str) -> String {
    let command = command.trim_end_matches(['\n', '\r']);
    if command.trim().is_empty() {
        return String::new();
    }
    let normalized = command.replace("\r\n", "\n").replace('\r', "\n").replace('\x1b', "");
    if !normalized.contains('\n') {
        return normalized;
    }
    if bracketed {
        return format_paste(&normalized, true);
    }
    single_line_unrun(&normalized, shell_name)
}

/// Encode a multiline `command` (already normalized to `\n` with ESC stripped)
/// as a single unrun line for `shell_name` when bracketed paste is not active.
fn single_line_unrun(command: &str, shell_name: &str) -> String {
    let shell = shell_name.to_ascii_lowercase();
    if shell.contains("pwsh") || shell.contains("powershell") {
        let lines: Vec<String> = command.split('\n').map(|line| format!("'{}'", line.replace('\'', "''"))).collect();
        return format!("Invoke-Expression (@({}) -join \"`n\")", lines.join(", "));
    }
    if matches!(shell.as_str(), "bash" | "zsh" | "ksh" | "mksh" | "pdksh") {
        let mut escaped = String::with_capacity(command.len() + 16);
        for ch in command.chars() {
            match ch {
                '\\' => escaped.push_str(r"\\"),
                '\'' => escaped.push_str(r"\'"),
                '\n' => escaped.push_str(r"\n"),
                '\t' => escaped.push_str(r"\t"),
                c => escaped.push(c),
            }
        }
        return format!("eval $'{escaped}'");
    }
    let lines: Vec<String> = command.split('\n').map(|line| format!("'{}'", line.replace('\'', r"'\''"))).collect();
    format!("eval \"$(printf '%s\\n' {})\"", lines.join(" "))
}

/// Queued unrun command waiting for the shell to finish starting up.
struct PendingUnrun {
    command: String,
    first_output_at: Option<std::time::Instant>,
    bracketed_at: Option<std::time::Instant>,
}

/// Events a [`TerminalView`] emits for its host.
#[derive(Clone, Debug)]
pub enum TerminalEvent {
    /// The shell set a new window title.
    TitleChanged,
    /// The shell process exited.
    Exited,
    /// Something was typed or pasted while the view is read-only (an
    /// agent's terminal being watched); it went nowhere.
    InputRefused,
    /// The program wrote its first output.
    FirstOutput,
    /// The terminal rang its bell.
    Bell,
}

/// Where an attached [`TerminalView`] (see [`TerminalView::attach_stream`])
/// sends input and size changes: the PTY's owner.
pub trait StreamLink: Send + Sync + 'static {
    /// Bytes typed or pasted into the terminal.
    fn write(&self, bytes: &[u8]);
    /// The grid changed size.
    fn resize(&self, columns: u16, lines: u16);
}

/// What arrives from the PTY of an attached [`TerminalView`].
#[derive(Clone, Debug)]
pub enum StreamEvent {
    /// Output written before this view attached (scrollback being
    /// replayed). Parsed like [`StreamEvent::Output`], but the terminal's
    /// replies to queries in it (cursor position, device attributes,
    /// colours) are dropped: they were answered when the output was new.
    Replay(Vec<u8>),
    /// Output, parsed into the grid in order.
    Output(Vec<u8>),
    /// The program exited with this code; or the stream ended (-1).
    Exited(i32),
}

/// Where input and resizes go.
enum PtyLink {
    /// alacritty's event loop over a PTY this view spawned.
    Local(Notifier),
    /// A PTY owned elsewhere.
    Stream(Arc<dyn StreamLink>),
}

/// Font and colors a terminal draws with.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalStyle {
    pub font_family: SharedString,
    pub font_size: Pixels,
    pub line_height: f32,
    pub palette: TerminalPalette,
}

/// The cursor a shell gets unless its program asks for another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalCursor {
    #[default]
    Block,
    Bar,
    Underline,
}

/// How a terminal behaves (dove's Settings › Terminal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalOptions {
    /// Lines of scrollback kept; older output is dropped.
    pub scrollback: usize,
    pub cursor: TerminalCursor,
    /// A finished mouse selection goes to the clipboard at once.
    pub copy_on_select: bool,
    /// Ctrl+click (Cmd+click on macOS) on a link opens it.
    pub open_links: bool,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self { scrollback: SCROLLBACK_LINES, cursor: TerminalCursor::Block, copy_on_select: false, open_links: true }
    }
}

impl TerminalOptions {
    fn config(&self) -> Config {
        let shape = match self.cursor {
            TerminalCursor::Block => CursorShape::Block,
            TerminalCursor::Bar => CursorShape::Beam,
            TerminalCursor::Underline => CursorShape::Underline,
        };
        Config { scrolling_history: self.scrollback, default_cursor_style: CursorStyle { shape, blinking: false }, ..Config::default() }
    }
}

/// The link at `column` of a row whose cells hold `cells`: a web address
/// (`http://`, `https://`) running through that column, up to the first
/// space or quote, without the punctuation that usually ends a sentence or
/// closes brackets around it.
fn url_at(cells: &[char], column: usize) -> Option<String> {
    const SCHEMES: [&str; 2] = ["https://", "http://"];
    let ends = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`' | '\0');
    let mut start = column.min(cells.len());
    while start > 0 && !ends(cells[start - 1]) {
        start -= 1;
    }
    let mut end = column;
    while end < cells.len() && !ends(cells[end]) {
        end += 1;
    }
    if column >= end {
        return None;
    }
    let word: String = cells[start..end].iter().collect();
    let at = SCHEMES.iter().filter_map(|scheme| word.find(scheme)).min()?;
    // The scheme must start at or before the clicked column.
    if start + word[..at].chars().count() > column {
        return None;
    }
    let mut url = &word[at..];
    loop {
        let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let trimmed = match trimmed.chars().last() {
            Some(close @ (')' | ']' | '}')) => {
                let open = match close {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if trimmed.matches(close).count() > trimmed.matches(open).count() { &trimmed[..trimmed.len() - 1] } else { trimmed }
            }
            _ => trimmed,
        };
        if trimmed.len() == url.len() {
            break;
        }
        url = trimmed;
    }
    let first = start + word[..at].chars().count();
    let real = SCHEMES.iter().all(|scheme| url.len() > scheme.len() || !url.starts_with(scheme));
    (real && column < first + url.chars().count()).then(|| url.to_owned())
}

/// The characters of the line through grid `point` as the program wrote it,
/// the rows it wrapped onto joined, and where `point` is among them: a wide
/// character (CJK) is one of them, not the two cells it covers.
fn wrapped_line(grid: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>, point: AlacPoint) -> (Vec<char>, usize) {
    let last = Column(grid.columns() - 1);
    let wraps = |line: Line| grid[line][last].flags.contains(Flags::WRAPLINE);
    let mut first = point.line;
    while first > grid.topmost_line() && wraps(first - 1) {
        first -= 1;
    }
    let mut end = point.line;
    while end < grid.bottommost_line() && wraps(end) {
        end += 1;
    }
    let mut cells = Vec::new();
    let mut column = 0;
    for line in first.0..=end.0 {
        let row = &grid[Line(line)];
        for at in 0..grid.columns() {
            let cell = &row[Column(at)];
            let spacer = cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
            if Line(line) == point.line && at == point.column.0 {
                // The second half of a wide character is that character.
                column = if cell.flags.contains(Flags::WIDE_CHAR_SPACER) { cells.len().saturating_sub(1) } else { cells.len() };
            }
            if !spacer {
                cells.push(cell.c);
            }
        }
    }
    (cells, column)
}

/// Forwards alacritty's events onto an async channel read on the GPUI thread.
#[derive(Clone)]
struct Listener {
    tx: smol::channel::Sender<AlacEvent>,
    /// Set while replayed output is parsed: replies to the program are dropped.
    mute_replies: Arc<AtomicBool>,
}

impl Listener {
    fn new(tx: smol::channel::Sender<AlacEvent>) -> Self {
        Self { tx, mute_replies: Arc::default() }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: AlacEvent) {
        let reply = matches!(
            event,
            AlacEvent::PtyWrite(_) | AlacEvent::ColorRequest(..) | AlacEvent::TextAreaSizeRequest(_) | AlacEvent::ClipboardLoad(..)
        );
        if reply && self.mute_replies.load(Ordering::Relaxed) {
            return;
        }
        // The receiver lives as long as the view; a send after it is gone has
        // nobody left to tell.
        let _ = self.tx.try_send(event);
    }
}

/// The terminal grid size in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GridSize {
    columns: usize,
    lines: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Pixel geometry of the most recent layout, used to map mouse positions to cells.
#[derive(Clone, Copy, Debug, Default)]
struct Geometry {
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    /// Height of the block cursor: the font's ascent plus descent, centred in the line.
    cursor_height: Pixels,
}

/// Minimum interval between `Wakeup`-driven repaints during high-throughput
/// PTY output (~60 Hz). Interactive keystrokes notify immediately when the
/// previous notify was more than one frame ago.
const WAKEUP_COALESCE: std::time::Duration = std::time::Duration::from_millis(16);

/// Two-generation cache of shaped terminal segments so unchanged rows do not
/// re-invoke DirectWrite / CoreText / HarfBuzz on every frame.
struct ShapedLineCache {
    font_family: SharedString,
    font_size_bits: u32,
    cell_width_bits: u32,
    current: HashMap<ShapedKey, gpui::ShapedLine>,
    previous: HashMap<ShapedKey, gpui::ShapedLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ShapedKey {
    text: String,
    bold: bool,
    italic: bool,
    color_bits: u32,
    underline: bool,
    strikethrough: bool,
}

impl ShapedLineCache {
    const MAX_ENTRIES: usize = 2048;

    fn new() -> Self {
        Self {
            font_family: SharedString::default(),
            font_size_bits: 0,
            cell_width_bits: 0,
            current: HashMap::new(),
            previous: HashMap::new(),
        }
    }

    fn begin_frame(&mut self, font_family: &SharedString, font_size: Pixels, cell_width: Pixels) {
        let size_bits = f32::from(font_size).to_bits();
        let width_bits = f32::from(cell_width).to_bits();
        if self.font_family != *font_family || self.font_size_bits != size_bits || self.cell_width_bits != width_bits {
            self.font_family = font_family.clone();
            self.font_size_bits = size_bits;
            self.cell_width_bits = width_bits;
            self.current.clear();
            self.previous.clear();
        } else {
            self.previous = std::mem::take(&mut self.current);
            if self.previous.len() > Self::MAX_ENTRIES {
                self.previous.clear();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn get_or_shape(
        &mut self,
        text: &str,
        bold: bool,
        italic: bool,
        color: Hsla,
        underline: bool,
        strikethrough: bool,
        run_font: &Font,
        font_size: Pixels,
        cell_width: Pixels,
        window: &mut Window,
    ) -> gpui::ShapedLine {
        let rgba = color.to_rgb();
        let color_bits = (((rgba.r * 255.0).round() as u32 & 0xff) << 24)
            | (((rgba.g * 255.0).round() as u32 & 0xff) << 16)
            | (((rgba.b * 255.0).round() as u32 & 0xff) << 8)
            | ((rgba.a * 255.0).round() as u32 & 0xff);
        let key = ShapedKey { text: text.to_owned(), bold, italic, color_bits, underline, strikethrough };
        if let Some(shaped) = self.current.get(&key) {
            return shaped.clone();
        }
        if let Some(shaped) = self.previous.remove(&key) {
            self.current.insert(key, shaped.clone());
            return shaped;
        }
        let run = TextRun {
            len: text.len(),
            font: run_font.clone(),
            color,
            background_color: None,
            underline: underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
            strikethrough: strikethrough.then(|| StrikethroughStyle { thickness: px(1.), color: Some(color) }),
        };
        let shaped = window.text_system().shape_line(SharedString::from(text.to_owned()), font_size, &[run], Some(cell_width));
        if self.current.len() < Self::MAX_ENTRIES {
            self.current.insert(key, shaped.clone());
        }
        shaped
    }
}

pub struct TerminalView {
    term: Arc<FairMutex<Term<Listener>>>,
    pty: PtyLink,
    focus_handle: FocusHandle,
    style: TerminalStyle,
    title: SharedString,
    shell_name: SharedString,
    working_directory: Option<PathBuf>,
    grid_size: GridSize,
    geometry: Geometry,
    exit_status: Option<i32>,
    /// Whether the view fills itself with the palette background. Off by
    /// default so the host's pane surface (glass) shows through; cell
    /// backgrounds, the selection and the cursor are always drawn.
    fill_background: bool,
    selecting: bool,
    /// Keys and pastes go nowhere (and say so with
    /// [`TerminalEvent::InputRefused`]), and no cursor is drawn: nothing
    /// typed would land there.
    read_only: bool,
    /// When a failed run's output should show where it went wrong: the
    /// colour of the failure lines ("… FAILED", "error: …"), and of the
    /// rest, which step back.
    failures: Option<FailureColors>,
    /// Whether the program has written anything yet.
    output_seen: bool,
    /// Whether the view says "process exited with code …" itself; a host
    /// that shows the exit its own way turns it off.
    exit_note: bool,
    /// Lines shown right after the output that are not the program's (an
    /// agent's pending request): the grid leaves room for them.
    after_text: Option<AfterText>,
    /// When the view was made: how long a program has been starting.
    started: std::time::Instant,
    /// Where a single-click drag started; becomes a selection once the mouse moves.
    pending_selection_start: Option<(AlacPoint, Side)>,
    /// Sub-line scroll remainder from precise (pixel) wheel deltas.
    scroll_remainder: f32,
    /// Scrollback, cursor, copy on select, links ([`Self::set_options`]).
    options: TerminalOptions,
    /// The process id of the program a PTY of the view's own runs; `None`
    /// for a stream, or when the system didn't say.
    pid: Option<u32>,
    /// Whether the grid took the size of its first layout (at once; later
    /// sizes wait for [`RESIZE_SETTLE`]).
    laid_out: bool,
    /// The size the grid takes once it has held for [`RESIZE_SETTLE`].
    pending_size: Option<GridSize>,
    resize_task: Option<Task<()>>,
    /// An unrun command queued for typing once the shell is ready for input.
    pending_unrun: Option<PendingUnrun>,
    pending_unrun_task: Option<Task<()>>,
    /// Coalesces rapid `AlacEvent::Wakeup` bursts to ~60 Hz while keeping
    /// isolated interactive keystrokes zero-latency.
    last_wakeup_notify: Option<std::time::Instant>,
    wakeup_coalesce: Option<Task<()>>,
    /// Cross-frame shaped segment cache shared with the paint closure.
    shaped_cache: Rc<std::cell::RefCell<ShapedLineCache>>,
    _events: Task<()>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl TerminalView {
    /// Spawn the default shell in `working_directory` and attach a view to it.
    pub fn spawn(working_directory: Option<PathBuf>, style: TerminalStyle, cx: &mut App) -> anyhow::Result<Entity<Self>> {
        let shell = dove_os::shells::default();
        Self::spawn_program(shell.program.to_string_lossy().into_owned(), shell.args, working_directory, style, cx)
    }

    /// Spawn `program` with `args` and attach a view to it.
    pub fn spawn_program(
        program: String,
        args: Vec<String>,
        working_directory: Option<PathBuf>,
        style: TerminalStyle,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        Self::spawn_program_with_env(program, args, working_directory, HashMap::new(), style, cx)
    }

    /// [`Self::spawn_program`], with `env` added to the program's
    /// environment.
    pub fn spawn_program_with_env(
        program: String,
        args: Vec<String>,
        working_directory: Option<PathBuf>,
        env: HashMap<String, String>,
        style: TerminalStyle,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        tty::setup_env();

        let grid_size = GridSize { columns: 80, lines: 24 };
        let shell_name: SharedString = std::path::Path::new(&program)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.clone())
            .into();

        let options = tty::Options {
            shell: Some(tty::Shell::new(program, args)),
            working_directory: working_directory.clone(),
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        let window_size =
            WindowSize { num_lines: grid_size.lines as u16, num_cols: grid_size.columns as u16, cell_width: 8, cell_height: 16 };
        let pty = tty::new(&options, window_size, 0)?;
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map(std::num::NonZeroU32::get);
        #[cfg(unix)]
        let pid = Some(pty.child().id());

        let (events_tx, events_rx) = smol::channel::unbounded();
        let listener = Listener::new(events_tx);
        let config = Config { scrolling_history: SCROLLBACK_LINES, ..Config::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &grid_size, listener.clone())));
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let notifier = Notifier(event_loop.channel());
        event_loop.spawn();

        let view = Self::build(term, PtyLink::Local(notifier), events_rx, shell_name, working_directory, grid_size, style, cx);
        view.update(cx, |view, _| view.pid = pid);
        Ok(view)
    }

    /// Attach a view to a PTY owned elsewhere: `events` delivers its output
    /// (read on a thread of its own until it ends) and `link` takes input
    /// and resizes. `size` is the PTY's current `(columns, lines)`, so
    /// replayed output lays out as it was written. `name` stands in for the
    /// shell's name in the title.
    pub fn attach_stream(
        link: Arc<dyn StreamLink>,
        events: impl Iterator<Item = StreamEvent> + Send + 'static,
        size: (u16, u16),
        name: SharedString,
        working_directory: Option<PathBuf>,
        style: TerminalStyle,
        cx: &mut App,
    ) -> anyhow::Result<Entity<Self>> {
        let grid_size = GridSize { columns: usize::from(size.0.max(2)), lines: usize::from(size.1.max(1)) };
        let (events_tx, events_rx) = smol::channel::unbounded();
        let listener = Listener::new(events_tx);
        let config = Config { scrolling_history: SCROLLBACK_LINES, ..Config::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &grid_size, listener.clone())));
        let reader_term = term.clone();
        std::thread::Builder::new().name("dove-terminal-stream".into()).spawn(move || {
            // The same parse-then-wake cycle alacritty's event loop runs.
            let mut parser: Processor = Processor::new();
            for event in events {
                match event {
                    StreamEvent::Replay(bytes) => {
                        listener.mute_replies.store(true, Ordering::Relaxed);
                        parser.advance(&mut *reader_term.lock(), &bytes);
                        listener.mute_replies.store(false, Ordering::Relaxed);
                        listener.send_event(AlacEvent::Wakeup);
                    }
                    StreamEvent::Output(bytes) => {
                        parser.advance(&mut *reader_term.lock(), &bytes);
                        listener.send_event(AlacEvent::Wakeup);
                    }
                    StreamEvent::Exited(code) => {
                        listener.send_event(AlacEvent::ChildExit(dove_os::process::exit_status(code)));
                        return;
                    }
                }
            }
            listener.send_event(AlacEvent::ChildExit(dove_os::process::exit_status(-1)));
        })?;
        Ok(Self::build(term, PtyLink::Stream(link), events_rx, name, working_directory, grid_size, style, cx))
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        term: Arc<FairMutex<Term<Listener>>>,
        pty: PtyLink,
        events_rx: smol::channel::Receiver<AlacEvent>,
        shell_name: SharedString,
        working_directory: Option<PathBuf>,
        grid_size: GridSize,
        style: TerminalStyle,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let events = cx.spawn(async move |this, cx| {
                while let Ok(event) = events_rx.recv().await {
                    let mut batch = vec![event];
                    while let Ok(event) = events_rx.try_recv() {
                        batch.push(event);
                    }
                    let alive = this.update(cx, |this: &mut TerminalView, cx| {
                        for event in batch {
                            this.handle_event(event, cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            });

            Self {
                term,
                pty,
                focus_handle: cx.focus_handle(),
                style,
                title: shell_name.clone(),
                shell_name,
                working_directory,
                grid_size,
                geometry: Geometry::default(),
                exit_status: None,
                fill_background: false,
                selecting: false,
                read_only: false,
                failures: None,
                output_seen: false,
                exit_note: true,
                after_text: None,
                started: std::time::Instant::now(),
                pending_selection_start: None,
                scroll_remainder: 0.,
                options: TerminalOptions::default(),
                pid: None,
                laid_out: false,
                pending_size: None,
                resize_task: None,
                pending_unrun: None,
                pending_unrun_task: None,
                last_wakeup_notify: None,
                wakeup_coalesce: None,
                shaped_cache: Rc::new(std::cell::RefCell::new(ShapedLineCache::new())),
                _events: events,
            }
        })
    }

    /// The title the shell set, or the shell's name.
    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    /// The name of the shell program, e.g. `pwsh`.
    pub fn shell_name(&self) -> SharedString {
        self.shell_name.clone()
    }

    pub fn working_directory(&self) -> Option<&PathBuf> {
        self.working_directory.as_ref()
    }

    /// The process id of the program the view's own PTY runs (`None` for a
    /// stream: its program runs elsewhere).
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// The exit code once the shell has exited.
    pub fn exit_status(&self) -> Option<i32> {
        self.exit_status
    }

    /// Grid size as `(columns, lines)`.
    pub fn grid_size(&self) -> (usize, usize) {
        (self.grid_size.columns, self.grid_size.lines)
    }

    pub fn set_style(&mut self, style: TerminalStyle, cx: &mut Context<Self>) {
        if self.style != style {
            self.style = style;
            cx.notify();
        }
    }

    /// Fill the view with the palette background instead of letting the host
    /// surface show through (the default).
    pub fn set_fill_background(&mut self, fill: bool, cx: &mut Context<Self>) {
        if self.fill_background != fill {
            self.fill_background = fill;
            cx.notify();
        }
    }

    /// Refuse typing and pasting (see [`TerminalEvent::InputRefused`]) and
    /// hide the cursor, or take them and show it again.
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Behave as `options` say from now on: scrollback, the cursor, copying
    /// a selection, opening links.
    pub fn set_options(&mut self, options: TerminalOptions, cx: &mut Context<Self>) {
        if self.options != options {
            self.options = options;
            self.term.lock().set_options(options.config());
            cx.notify();
        }
    }

    /// The link under grid `point`: the web address written there. A link
    /// a program puts behind other text (OSC 8) isn't used: what opens is
    /// the address on screen.
    fn link_at(&self, point: AlacPoint) -> Option<String> {
        let term = self.term.lock();
        let grid = term.grid();
        if point.line < grid.topmost_line() || point.line > grid.bottommost_line() {
            return None;
        }
        let (cells, column) = wrapped_line(grid, point);
        url_at(&cells, column)
    }

    /// Draw the lines that report a failure ([`is_failure_line`]) in
    /// `colors.failure` and the others in `colors.rest`, or everything as
    /// the program wrote it again (`None`).
    pub fn mark_failures(&mut self, colors: Option<FailureColors>, cx: &mut Context<Self>) {
        if self.failures != colors {
            self.failures = colors;
            cx.notify();
        }
    }

    /// Whether the program has written anything yet.
    pub fn has_output(&self) -> bool {
        self.output_seen
    }

    /// When the view was made.
    pub fn started(&self) -> std::time::Instant {
        self.started
    }

    /// Whether the view says "process exited with code …" itself.
    pub fn set_exit_note(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.exit_note != shown {
            self.exit_note = shown;
            cx.notify();
        }
    }

    /// Show `after` right below the last line of output (or nothing more,
    /// `None`); the grid gives up `after.lines` rows so it always fits.
    pub fn set_after_text(&mut self, after: Option<AfterText>, cx: &mut Context<Self>) {
        self.after_text = after;
        cx.notify();
    }

    /// How far below the view's top the text ends: just under the last line
    /// on screen that holds any (the top padding when none does).
    fn text_bottom(&self) -> Pixels {
        let term = self.term.lock();
        let grid = term.grid();
        let offset = grid.display_offset() as i32;
        let last = grid.last_column();
        let filled = (0..grid.screen_lines()).rev().find(|&row| {
            let line = Line(row as i32 - offset);
            !term.bounds_to_string(AlacPoint::new(line, Column(0)), AlacPoint::new(line, last)).trim_end().is_empty()
        });
        PADDING_Y + self.geometry.line_height * filled.map_or(0, |row| row + 1) as f32
    }

    /// The selected text, if anything is selected.
    pub fn selection_text(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|text| !text.is_empty())
    }

    /// Select the whole scrollback and screen.
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        let grid = term.grid();
        let (top, bottom, last) = (grid.topmost_line(), grid.bottommost_line(), grid.last_column());
        let mut selection = Selection::new(SelectionType::Simple, AlacPoint::new(top, Column(0)), Side::Left);
        selection.update(AlacPoint::new(bottom, last), Side::Right);
        term.selection = Some(selection);
        drop(term);
        cx.notify();
    }

    /// Clear the screen and the scrollback. With `redraw`, the shell is
    /// asked (Ctrl L) to draw its prompt again.
    pub fn clear(&mut self, redraw: bool, cx: &mut Context<Self>) {
        {
            let mut term = self.term.lock();
            term.selection = None;
            term.grid_mut().clear_history();
            term.clear_screen(ClearMode::All);
            term.goto(0, 0);
        }
        if redraw {
            self.write(b"\x0c".as_slice());
        }
        cx.notify();
    }

    /// The last `count` lines that hold text, scrollback included, oldest
    /// first and without trailing spaces.
    pub fn last_lines(&self, count: usize) -> Vec<String> {
        let term = self.term.lock();
        let grid = term.grid();
        let (top, bottom, last) = (grid.topmost_line(), grid.bottommost_line(), grid.last_column());
        let mut lines = Vec::new();
        let mut line = bottom;
        while line >= top && lines.len() < count {
            let text = term.bounds_to_string(AlacPoint::new(line, Column(0)), AlacPoint::new(line, last));
            let text = text.trim_end().to_string();
            if !text.is_empty() {
                lines.push(text);
            }
            line -= 1;
        }
        lines.reverse();
        lines
    }

    /// The text on the cursor's row before the cursor, without trailing
    /// spaces: a shell waiting for a command shows its prompt there (and
    /// what was typed after it); while a command runs it is mostly empty.
    pub fn cursor_line(&self) -> String {
        let term = self.term.lock();
        let point = term.grid().cursor.point;
        if point.column.0 == 0 {
            return String::new();
        }
        let end = AlacPoint::new(point.line, Column(point.column.0 - 1));
        term.bounds_to_string(AlacPoint::new(point.line, Column(0)), end).trim_end().to_string()
    }

    /// Write raw bytes to the shell.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        match &self.pty {
            PtyLink::Local(notifier) => {
                let _ = notifier.0.send(Msg::Input(bytes.into()));
            }
            PtyLink::Stream(link) => link.write(&bytes.into()),
        }
    }

    /// Paste text, bracketed when the application asked for it.
    pub fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.read_only {
            cx.emit(TerminalEvent::InputRefused);
            return;
        }
        self.cancel_pending_unrun();
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let payload = format_paste(text, bracketed);
        self.scroll_to_bottom(cx);
        self.write(payload.into_bytes());
    }

    /// Queue `command` to be typed into the shell without running it once the
    /// shell is ready for input (prompt drawn and bracketed paste enabled, or
    /// output settled for shells that do not enable bracketed paste).
    pub fn type_unrun_when_ready(&mut self, command: String, cx: &mut Context<Self>) {
        let trimmed = command.trim_end_matches(['\n', '\r']);
        if trimmed.trim().is_empty() || self.read_only || self.exit_status.is_some() {
            return;
        }
        let now = std::time::Instant::now();
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.pending_unrun = Some(PendingUnrun {
            command: trimmed.to_owned(),
            first_output_at: self.output_seen.then_some(now),
            bracketed_at: (self.output_seen && bracketed).then_some(now),
        });
        self.schedule_pending_unrun(cx);
    }

    fn cancel_pending_unrun(&mut self) {
        self.pending_unrun = None;
        self.pending_unrun_task = None;
    }

    fn schedule_pending_unrun(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_unrun.as_mut() else {
            return;
        };
        let now = std::time::Instant::now();
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        if self.output_seen && pending.first_output_at.is_none() {
            pending.first_output_at = Some(now);
        }
        if self.output_seen && bracketed && pending.bracketed_at.is_none() {
            pending.bracketed_at = Some(now);
        }
        let delay = if let Some(since) = pending.bracketed_at {
            let remaining = UNRUN_BRACKETED_MAX.saturating_sub(since.elapsed());
            if remaining.is_zero() {
                self.flush_pending_unrun(cx);
                return;
            }
            UNRUN_BRACKETED_SETTLE.min(remaining)
        } else if let Some(since) = pending.first_output_at {
            let remaining = UNRUN_PLAIN_MAX.saturating_sub(since.elapsed());
            if remaining.is_zero() {
                self.flush_pending_unrun(cx);
                return;
            }
            UNRUN_PLAIN_SETTLE.min(remaining)
        } else {
            UNRUN_SILENT_MAX
        };
        self.pending_unrun_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| this.flush_pending_unrun(cx));
        }));
    }

    fn flush_pending_unrun(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_unrun.take() else {
            return;
        };
        self.pending_unrun_task = None;
        if self.read_only || self.exit_status.is_some() {
            return;
        }
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let payload = format_unrun_command(&pending.command, bracketed, self.shell_name.as_ref());
        if !payload.is_empty() {
            self.scroll_to_bottom(cx);
            self.write(payload.into_bytes());
        }
    }

    /// Copy the selection to the clipboard. Returns whether there was one.
    pub fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let text = self.term.lock().selection_to_string();
        match text {
            Some(text) if !text.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                true
            }
            _ => false,
        }
    }

    /// Copy the selection and clear it, as a copy by key or menu does.
    /// Returns whether there was one.
    fn copy_and_clear(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.copy(cx) {
            return false;
        }
        self.term.lock().selection = None;
        cx.notify();
        true
    }

    /// Whether any cell on screen holds a character.
    fn shows_text(&self) -> bool {
        self.term.lock().grid().display_iter().any(|cell| !matches!(cell.c, ' ' | '\0'))
    }

    /// Copy, by shortcut or the Edit menu. With nothing selected it does
    /// nothing: the chord is not sent to the shell.
    fn on_copy(&mut self, _: &input::Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_and_clear(cx);
    }

    fn on_paste(&mut self, _: &input::Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste(&text, cx);
        }
    }

    fn handle_event(&mut self, event: AlacEvent, cx: &mut Context<Self>) {
        match event {
            AlacEvent::Wakeup => {
                // ConPTY and some shells write mode switches before any text:
                // the shell has started once something shows on screen.
                if !self.output_seen && self.shows_text() {
                    self.output_seen = true;
                    cx.emit(TerminalEvent::FirstOutput);
                }
                if self.pending_unrun.is_some() {
                    self.schedule_pending_unrun(cx);
                }
                let now = std::time::Instant::now();
                let remaining = self.last_wakeup_notify.and_then(|last| WAKEUP_COALESCE.checked_sub(now.saturating_duration_since(last)));
                match remaining {
                    None => {
                        self.last_wakeup_notify = Some(now);
                        self.wakeup_coalesce = None;
                        cx.notify();
                    }
                    Some(delay) if self.wakeup_coalesce.is_none() => {
                        self.wakeup_coalesce = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(delay).await;
                            let _ = this.update(cx, |this, cx| {
                                this.wakeup_coalesce = None;
                                this.last_wakeup_notify = Some(std::time::Instant::now());
                                cx.notify();
                            });
                        }));
                    }
                    Some(_) => {}
                }
            }
            AlacEvent::MouseCursorDirty | AlacEvent::CursorBlinkingChange => cx.notify(),
            AlacEvent::Title(title) => {
                self.title = title.into();
                cx.emit(TerminalEvent::TitleChanged);
                cx.notify();
            }
            AlacEvent::ResetTitle => {
                self.title = self.shell_name.clone();
                cx.emit(TerminalEvent::TitleChanged);
                cx.notify();
            }
            AlacEvent::ClipboardStore(_, text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            AlacEvent::ClipboardLoad(_, format) => {
                let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                self.write(format(&text).into_bytes());
            }
            AlacEvent::ColorRequest(index, format) => {
                let rgb = self.style.palette.rgb_for_index(index);
                self.write(format(rgb).into_bytes());
            }
            AlacEvent::PtyWrite(text) => self.write(text.into_bytes()),
            AlacEvent::TextAreaSizeRequest(format) => {
                let size = self.window_size();
                self.write(format(size).into_bytes());
            }
            AlacEvent::Bell => cx.emit(TerminalEvent::Bell),
            AlacEvent::ChildExit(status) => {
                self.cancel_pending_unrun();
                self.exit_status = Some(status.code().unwrap_or(-1));
                cx.emit(TerminalEvent::Exited);
                cx.notify();
            }
            AlacEvent::Exit => {
                self.cancel_pending_unrun();
                if self.exit_status.is_none() {
                    self.exit_status = Some(0);
                    cx.emit(TerminalEvent::Exited);
                }
                cx.notify();
            }
        }
    }

    fn window_size(&self) -> WindowSize {
        WindowSize {
            num_lines: self.grid_size.lines as u16,
            num_cols: self.grid_size.columns as u16,
            cell_width: f32::from(self.geometry.cell_width).max(1.) as u16,
            cell_height: f32::from(self.geometry.line_height).max(1.) as u16,
        }
    }

    /// Apply a layout. The grid and the PTY take a new cell count once it
    /// has held for [`RESIZE_SETTLE`] (the first layout's at once); `None`
    /// (no room for a line: the pane is collapsed or being laid out) keeps
    /// the size they have.
    fn set_geometry(&mut self, geometry: Geometry, grid_size: Option<GridSize>, cx: &mut Context<Self>) {
        self.geometry = geometry;
        let Some(grid_size) = grid_size.filter(|size| *size != self.grid_size) else {
            self.pending_size = None;
            self.resize_task = None;
            return;
        };
        if !self.laid_out {
            self.laid_out = true;
            self.resize(grid_size);
            return;
        }
        if self.pending_size == Some(grid_size) {
            return;
        }
        self.pending_size = Some(grid_size);
        // A newer size restarts the wait (the older task is dropped).
        self.resize_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RESIZE_SETTLE).await;
            let _ = this.update(cx, |this, cx| {
                this.resize_task = None;
                if let Some(size) = this.pending_size.take() {
                    this.resize(size);
                    cx.notify();
                }
            });
        }));
    }

    /// Resize the grid and the PTY.
    fn resize(&mut self, grid_size: GridSize) {
        self.grid_size = grid_size;
        self.term.lock().resize(grid_size);
        match &self.pty {
            PtyLink::Local(notifier) => {
                let _ = notifier.0.send(Msg::Resize(self.window_size()));
            }
            PtyLink::Stream(link) => link.resize(grid_size.columns as u16, grid_size.lines as u16),
        }
    }

    fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        let mut term = self.term.lock();
        if term.grid().display_offset() != 0 {
            term.scroll_display(Scroll::Bottom);
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let mods = keystroke.modifiers;

        if mods.shift && !mods.control && !mods.alt {
            match keystroke.key.as_str() {
                "pageup" => {
                    self.term.lock().scroll_display(Scroll::PageUp);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "pagedown" => {
                    self.term.lock().scroll_display(Scroll::PageDown);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // On Windows plain Ctrl+C copies what is selected (and clears it);
        // with nothing selected it goes on to the shell as ^C. macOS copies
        // with Cmd+C, Linux with Ctrl+Shift+C.
        if cfg!(windows) && is_plain_ctrl(keystroke, "c") && self.copy_and_clear(cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        let mode = *self.term.lock().mode();
        if let Some(bytes) = keys::to_esc_bytes(keystroke, mode) {
            if self.read_only {
                cx.emit(TerminalEvent::InputRefused);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            {
                let mut term = self.term.lock();
                term.selection = None;
            }
            self.cancel_pending_unrun();
            self.scroll_to_bottom(cx);
            self.write(bytes);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn grid_point(&self, position: Point<Pixels>) -> (AlacPoint, Side) {
        let geometry = self.geometry;
        let cell_width = f32::from(geometry.cell_width).max(1.);
        let line_height = f32::from(geometry.line_height).max(1.);
        let x = f32::from(position.x - geometry.origin.x).max(0.);
        let y = f32::from(position.y - geometry.origin.y).max(0.);
        let column = ((x / cell_width) as usize).min(self.grid_size.columns.saturating_sub(1));
        let row = ((y / line_height) as usize).min(self.grid_size.lines.saturating_sub(1));
        let side = if x % cell_width > cell_width / 2. { Side::Right } else { Side::Left };
        let offset = self.term.lock().grid().display_offset() as i32;
        (AlacPoint::new(Line(row as i32 - offset), Column(column)), side)
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        let (point, side) = self.grid_point(event.position);
        if self.options.open_links
            && event.modifiers.secondary(cx)
            && let Some(link) = self.link_at(point)
        {
            cx.open_url(&link);
            return;
        }
        let ty = match event.click_count {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        let mut term = self.term.lock();
        term.selection = (event.click_count > 1).then(|| Selection::new(ty, point, side));
        drop(term);
        self.selecting = true;
        if event.click_count == 1 {
            self.pending_selection_start = Some((point, side));
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (point, side) = self.grid_point(event.position);
        let mut term = self.term.lock();
        match term.selection.as_mut() {
            Some(selection) => selection.update(point, side),
            None => {
                if let Some((start, start_side)) = self.pending_selection_start.take() {
                    let mut selection = Selection::new(SelectionType::Simple, start, start_side);
                    selection.update(point, side);
                    term.selection = Some(selection);
                }
            }
        }
        drop(term);
        cx.notify();
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selecting && self.pending_selection_start.is_none();
        self.selecting = false;
        self.pending_selection_start = None;
        if selected && self.options.copy_on_select {
            self.copy(cx);
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line_height = self.geometry.line_height.max(px(1.));
        let delta = f32::from(event.delta.pixel_delta(line_height).y) / f32::from(line_height) + self.scroll_remainder;
        let lines = delta.trunc() as i32;
        self.scroll_remainder = delta - lines as f32;
        if lines == 0 {
            return;
        }

        let mode = *self.term.lock().mode();
        if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs (less, vim) get arrow keys instead of scrollback.
            let key: &[u8] = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            let mut bytes = Vec::with_capacity(key.len() * lines.unsigned_abs() as usize);
            for _ in 0..lines.unsigned_abs() {
                bytes.extend_from_slice(key);
            }
            self.write(bytes);
        } else {
            self.term.lock().scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
        cx.stop_propagation();
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// One run of same-styled cells, painted at a column offset.
struct Segment {
    column: usize,
    end_column: usize,
    text: String,
    bold: bool,
    italic: bool,
    color: Hsla,
    underline: bool,
    strikethrough: bool,
    has_wide: bool,
}

/// Everything paint needs, captured from the terminal under its lock.
struct Frame {
    geometry: Geometry,
    /// `None` leaves the view transparent.
    background: Option<Hsla>,
    rects: Vec<(usize, Range<usize>, Hsla)>,
    rows: Vec<Vec<Segment>>,
    cursor: Option<CursorPaint>,
}

struct CursorPaint {
    row: usize,
    column: usize,
    width_cells: usize,
    shape: CursorShape,
    color: Hsla,
    text: Option<(String, bool, bool, Hsla)>,
}

impl TerminalView {
    fn build_frame(&self, geometry: Geometry, focused: bool) -> Frame {
        build_frame_from_term(
            &self.term,
            &self.style.palette,
            self.grid_size,
            geometry,
            focused,
            self.read_only,
            self.exit_status.is_none(),
            self.fill_background,
            self.failures,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn build_frame_from_term(
    term: &Arc<FairMutex<Term<Listener>>>,
    palette: &TerminalPalette,
    grid_size: GridSize,
    geometry: Geometry,
    focused: bool,
    read_only: bool,
    running: bool,
    fill_background: bool,
    failures: Option<FailureColors>,
) -> Frame {
    let term = term.lock();
    let content = term.renderable_content();
    let offset = content.display_offset as i32;
    let selection = content.selection;
    let lines = grid_size.lines;

    let mut rects: Vec<(usize, Range<usize>, Hsla)> = Vec::new();
    let mut rows: Vec<Vec<Segment>> = (0..lines).map(|_| Vec::new()).collect();
    let cursor_point = content.cursor.point;
    let mut cursor_cell: Option<(String, bool, bool, Hsla, bool)> = None;

    for indexed in content.display_iter {
        let row = indexed.point.line.0 + offset;
        if row < 0 || row as usize >= lines {
            continue;
        }
        let row = row as usize;
        let column = indexed.point.column.0;
        let cell = indexed.cell;
        let flags = cell.flags;
        if flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }

        let mut fg = palette.resolve(cell.fg, content.colors);
        let mut bg = palette.resolve(cell.bg, content.colors);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::DIM) {
            fg.a *= 0.7;
        }
        let selected = selection.is_some_and(|range| range.contains(indexed.point));
        if selected {
            bg = palette.selection;
        }
        let width = if flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };

        if bg != palette.background {
            match rects.last_mut() {
                Some((r, span, color)) if *r == row && span.end == column && *color == bg => {
                    span.end = column + width;
                }
                _ => rects.push((row, column..column + width, bg)),
            }
        }

        let hidden = flags.contains(Flags::HIDDEN);
        let extra = cell.zerowidth();
        let is_cursor = indexed.point == cursor_point;
        let is_blank = hidden || (cell.c == ' ' && extra.is_none());
        if is_blank && !is_cursor {
            continue;
        }

        let bold = flags.contains(Flags::BOLD);
        let italic = flags.contains(Flags::ITALIC);

        if is_cursor {
            let mut text = String::new();
            if !hidden {
                text.push(cell.c);
                if let Some(extra) = extra {
                    text.extend(extra);
                }
            }
            cursor_cell = Some((text, bold, italic, bg, width == 2));
            if is_blank {
                continue;
            }
        }

        let underline = flags.intersects(Flags::ALL_UNDERLINES);
        let strikethrough = flags.contains(Flags::STRIKEOUT);
        let cell_wide = width == 2 || (cell.c.len_utf8() > 1 && is_wide(cell.c));

        let segments = &mut rows[row];
        let extend = !cell_wide
            && segments.last().is_some_and(|last| {
                last.end_column == column
                    && !last.has_wide
                    && last.color == fg
                    && last.bold == bold
                    && last.italic == italic
                    && last.underline == underline
                    && last.strikethrough == strikethrough
            });
        if extend {
            let last = segments.last_mut().unwrap();
            last.text.push(cell.c);
            if let Some(extra) = extra {
                last.text.extend(extra);
            }
            last.end_column = column + 1;
        } else {
            let mut text = String::with_capacity(8);
            text.push(cell.c);
            if let Some(extra) = extra {
                text.extend(extra);
            }
            segments.push(Segment {
                column,
                end_column: column + width,
                text,
                bold,
                italic,
                color: fg,
                underline,
                strikethrough,
                has_wide: cell_wide,
            });
        }
    }

    let cursor_row = cursor_point.line.0 + offset;
    // Nothing typed lands anywhere once the program has exited.
    let cursor = (!read_only && running && content.cursor.shape != CursorShape::Hidden && cursor_row >= 0 && (cursor_row as usize) < lines)
        .then(|| {
            let (text, bold, italic, _, wide) = cursor_cell.unwrap_or_else(|| (String::new(), false, false, palette.background, false));
            let shape = if focused { content.cursor.shape } else { CursorShape::HollowBlock };
            CursorPaint {
                row: cursor_row as usize,
                column: cursor_point.column.0,
                width_cells: if wide { 2 } else { 1 },
                shape,
                color: palette.cursor,
                text: (shape == CursorShape::Block && !text.trim().is_empty()).then_some((text, bold, italic, palette.background)),
            }
        });
    if let Some(colors) = failures {
        for segments in &mut rows {
            let line: String = segments.iter().map(|segment| segment.text.as_str()).collect();
            let color = if is_failure_line(&line) { colors.failure } else { colors.rest };
            for segment in segments.iter_mut() {
                segment.color = color;
            }
        }
    }

    Frame { geometry, background: fill_background.then_some(palette.background), rects, rows, cursor }
}

fn bench_palette() -> TerminalPalette {
    let mut ansi = [Hsla::white(); 16];
    for (i, slot) in ansi.iter_mut().enumerate() {
        *slot = Hsla { h: (i as f32) / 16.0, s: 0.7, l: 0.6, a: 1.0 };
    }
    TerminalPalette {
        foreground: Hsla::white(),
        background: Hsla::black(),
        cursor: Hsla::white(),
        selection: Hsla { h: 0.6, s: 0.5, l: 0.3, a: 0.5 },
        ansi,
    }
}

/// Benchmark helper for `examples/bench_terminal.rs`: feeds `ansi_stream` into a
/// `cols`×`rows` terminal and builds `frames` frames, returning total segments.
#[doc(hidden)]
pub fn bench_build_frames(cols: usize, rows: usize, ansi_stream: &[u8], frames: usize) -> usize {
    let grid_size = GridSize { columns: cols.max(2), lines: rows.max(1) };
    let (events_tx, _events_rx) = smol::channel::unbounded();
    let listener = Listener::new(events_tx);
    let term = Arc::new(FairMutex::new(Term::new(Config::default(), &grid_size, listener)));
    let mut parser: Processor = Processor::new();
    parser.advance(&mut *term.lock(), ansi_stream);
    let palette = bench_palette();
    let mut total = 0usize;
    for _ in 0..frames {
        let frame = build_frame_from_term(&term, &palette, grid_size, Geometry::default(), true, false, true, false, None);
        total += frame.rows.iter().map(Vec::len).sum::<usize>();
    }
    total
}

fn is_wide(ch: char) -> bool {
    // Wide glyphs always start their own segment; see `build_frame`.
    matches!(ch as u32, 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1FAFF | 0x20000..=0x3FFFD)
}

/// How a failed run's output is drawn (see [`TerminalView::mark_failures`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FailureColors {
    /// The lines that say what failed.
    pub failure: Hsla,
    /// Every other line.
    pub rest: Hsla,
}

/// Lines a host shows right after the output (see
/// [`TerminalView::set_after_text`]): how many rows they take, and how to
/// draw them, at each render.
pub struct AfterText {
    pub lines: usize,
    pub render: Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>,
}

/// Whether a line of output reports a failure: a test that failed, a test
/// run's failed result, a compiler or tool error, a panic.
fn is_failure_line(line: &str) -> bool {
    let line = line.trim_start();
    line.contains("FAILED") || line.starts_with("error") || line.contains("panicked at")
}

fn paint_frame(
    frame: Frame,
    bounds: Bounds<Pixels>,
    font_family: &SharedString,
    font_size: Pixels,
    cache: &mut ShapedLineCache,
    window: &mut Window,
    cx: &mut App,
) {
    let Geometry { origin, cell_width, line_height, cursor_height } = frame.geometry;
    cache.begin_frame(font_family, font_size, cell_width);

    if let Some(background) = frame.background {
        window.paint_quad(fill(bounds, background));
    }

    for (row, span, color) in &frame.rects {
        let rect = Bounds::new(
            point(origin.x + cell_width * span.start as f32, origin.y + line_height * *row as f32),
            size(cell_width * span.len() as f32, line_height),
        );
        window.paint_quad(fill(rect, *color));
    }

    let base_font = font(font_family.clone());
    let mut bold_font = base_font.clone();
    bold_font.weight = FontWeight::BOLD;
    let mut italic_font = base_font.clone();
    italic_font.style = FontStyle::Italic;
    let mut bold_italic_font = bold_font.clone();
    bold_italic_font.style = FontStyle::Italic;
    let pick_font = |bold: bool, italic: bool| match (bold, italic) {
        (false, false) => &base_font,
        (true, false) => &bold_font,
        (false, true) => &italic_font,
        (true, true) => &bold_italic_font,
    };

    for (row, segments) in frame.rows.iter().enumerate() {
        let y = origin.y + line_height * row as f32;
        for segment in segments {
            let x = origin.x + cell_width * segment.column as f32;
            let shaped = cache.get_or_shape(
                &segment.text,
                segment.bold,
                segment.italic,
                segment.color,
                segment.underline,
                segment.strikethrough,
                pick_font(segment.bold, segment.italic),
                font_size,
                cell_width,
                window,
            );
            let _ = shaped.paint(point(x, y), line_height, TextAlign::Left, None, window, cx);
        }
    }

    if let Some(cursor) = frame.cursor {
        let at = point(origin.x + cell_width * cursor.column as f32, origin.y + line_height * cursor.row as f32);
        let full = Bounds::new(at, size(cell_width * cursor.width_cells as f32, line_height));
        // Block and hollow cursors cover the glyph box, not the whole line.
        let glyph_box = Bounds::new(point(at.x, at.y + ((line_height - cursor_height) / 2.).round()), size(full.size.width, cursor_height));
        match cursor.shape {
            CursorShape::Block => {
                window.paint_quad(fill(glyph_box, cursor.color).corner_radii(CURSOR_RADIUS));
                if let Some((text, bold, italic, color)) = &cursor.text {
                    let shaped = cache.get_or_shape(
                        text,
                        *bold,
                        *italic,
                        *color,
                        false,
                        false,
                        pick_font(*bold, *italic),
                        font_size,
                        cell_width,
                        window,
                    );
                    let _ = shaped.paint(at, line_height, TextAlign::Left, None, window, cx);
                }
            }
            CursorShape::Underline => {
                let rect = Bounds::new(point(at.x, at.y + line_height - px(2.)), size(full.size.width, px(2.)));
                window.paint_quad(fill(rect, cursor.color));
            }
            CursorShape::Beam => {
                window.paint_quad(fill(Bounds::new(at, size(px(2.), line_height)), cursor.color));
            }
            CursorShape::HollowBlock => {
                window.paint_quad(outline(glyph_box, cursor.color, gpui::BorderStyle::Solid).corner_radii(CURSOR_RADIUS));
            }
            CursorShape::Hidden => {}
        }
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let focused = self.focus_handle.is_focused(window);
        let style = self.style.clone();
        let exited = self.exit_status.filter(|_| self.exit_note);
        let fill_background = self.fill_background;
        let after_text = self.after_text.as_ref().map(|after| (after.lines, self.text_bottom(), (after.render)(window, cx)));
        let reserved = after_text.as_ref().map_or(0, |(lines, _, _)| *lines);

        div()
            .id("dove-terminal")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            // A screen reader hears the terminal by its title and reads its
            // last lines (read only while one is listening).
            .role(gpui::Role::Terminal)
            .aria_label(self.title())
            .when(window.is_a11y_active(), |this| this.aria_value(self.last_lines(40).join("\n")))
            .size_full()
            .relative()
            .when(fill_background, |this| this.bg(style.palette.background))
            .cursor_text()
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_paste))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(
                canvas(
                    {
                        let style = style.clone();
                        move |bounds, window, cx| {
                            let base_font = font(style.font_family.clone());
                            let font_id = window.text_system().resolve_font(&base_font);
                            let cell_width = window
                                .text_system()
                                .advance(font_id, style.font_size, 'm')
                                .map(|advance| advance.width)
                                .unwrap_or(style.font_size * 0.6);
                            let line_height = (style.font_size * style.line_height).round();
                            let text_system = window.text_system();
                            let cursor_height = (text_system.ascent(font_id, style.font_size)
                                + text_system.descent(font_id, style.font_size).abs())
                            .floor()
                            .min(line_height);
                            let inner_width = (bounds.size.width - PADDING_X * 2.).max(px(0.));
                            let inner_height = (bounds.size.height - PADDING_Y * 2. - line_height * reserved as f32).max(px(0.));
                            // No room for a line of two cells: keep the size.
                            let (columns, lines) =
                                ((inner_width / cell_width).floor() as usize, (inner_height / line_height).floor() as usize);
                            let grid_size = (columns >= 2 && lines >= 1).then_some(GridSize { columns, lines });
                            let geometry = Geometry {
                                origin: point(bounds.origin.x + PADDING_X, bounds.origin.y + PADDING_Y),
                                cell_width,
                                line_height,
                                cursor_height,
                            };
                            view.update(cx, |view, cx| {
                                view.set_geometry(geometry, grid_size, cx);
                                view.build_frame(geometry, focused)
                            })
                        }
                    },
                    {
                        let shaped_cache = self.shaped_cache.clone();
                        move |bounds, frame, window, cx| {
                            // A grid still at its old size while a new one settles
                            // stays inside the view.
                            let mut cache = shaped_cache.borrow_mut();
                            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                                paint_frame(frame, bounds, &style.font_family, style.font_size, &mut cache, window, cx)
                            })
                        }
                    },
                )
                .size_full(),
            )
            .when_some(after_text, |this, (_, top, element)| {
                this.child(div().absolute().left(PADDING_X).right(PADDING_X).top(top).child(element))
            })
            .when_some(exited, |this, code| {
                this.child(
                    div()
                        .absolute()
                        .bottom(px(6.))
                        .right(px(10.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .text_size(px(12.))
                        .bg(self.style.palette.selection)
                        .text_color(self.style.palette.foreground)
                        .child(format!("process exited with code {code}")),
                )
            })
    }
}

/// Whether `keystroke` is Ctrl with `key` and no other modifier.
fn is_plain_ctrl(keystroke: &gpui::Keystroke, key: &str) -> bool {
    let mods = keystroke.modifiers;
    mods.control && !mods.shift && !mods.alt && !mods.platform && !mods.function && keystroke.key == key
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::grid::Dimensions as _;

    use super::{format_paste, format_unrun_command, is_failure_line, url_at};

    fn cells(line: &str) -> Vec<char> {
        line.chars().collect()
    }

    #[test]
    fn a_click_on_a_url_finds_all_of_it() {
        let line = cells("see https://example.com/a?b=1 for more");
        assert_eq!(url_at(&line, 4).as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(url_at(&line, 20).as_deref(), Some("https://example.com/a?b=1"));
        // Words around it are not links.
        assert_eq!(url_at(&line, 0), None);
        assert_eq!(url_at(&line, 32), None);
    }

    #[test]
    fn sentence_punctuation_and_unmatched_brackets_stay_out() {
        let line = cells("(docs: http://localhost:3000/x).");
        assert_eq!(url_at(&line, 10).as_deref(), Some("http://localhost:3000/x"));
        let wiki = cells("https://en.wikipedia.org/wiki/Rust_(language)");
        assert_eq!(url_at(&wiki, 3).as_deref(), Some("https://en.wikipedia.org/wiki/Rust_(language)"));
        // A bare scheme is no link.
        assert_eq!(url_at(&cells("https://"), 2), None);
    }

    #[test]
    fn failures_are_the_failed_tests_errors_and_panics() {
        assert!(is_failure_line("test gutter::zero_means_off ... FAILED"));
        assert!(is_failure_line("test result: FAILED. 10 passed; 2 failed"));
        assert!(is_failure_line("error[E0308]: mismatched types"));
        assert!(is_failure_line("  error: could not compile `dove-git`"));
        assert!(is_failure_line("thread 'main' panicked at src/gutter.rs:42:9:"));
        assert!(!is_failure_line("test gutter::debounce_respects_setting ... ok"));
        assert!(!is_failure_line("running 12 tests"));
        // A word inside a line is not an error line.
        assert!(!is_failure_line("warning: unused variable `error`"));
    }

    #[test]
    fn plain_ctrl_v_pastes_only_on_windows() {
        use gpui::{Action as _, KeyContext, Keymap, Keystroke};
        let keymap = Keymap::new(super::bindings());
        let stack = [KeyContext::parse(super::KEY_CONTEXT).unwrap()];
        let action =
            |keys| keymap.bindings_for_input(&[Keystroke::parse(keys).unwrap()], &stack).0.first().map(|binding| binding.action().name());
        let paste = super::input::Paste.name();
        assert_eq!(action("ctrl-v"), cfg!(windows).then_some(paste), "Linux's Ctrl+V is the shell's quoted insert");
        assert_eq!(action("ctrl-c"), None, "Ctrl+C is the shell's interrupt");
        assert_eq!(action("ctrl-shift-v"), Some(paste));
        assert_eq!(action("shift-insert"), Some(paste));
    }

    #[test]
    fn only_web_addresses_open() {
        assert_eq!(url_at(&cells("run file:///tmp/setup.command"), 8), None);
        assert_eq!(url_at(&cells("see https://docs.rs"), 8).as_deref(), Some("https://docs.rs"));
    }

    #[test]
    fn a_link_runs_on_past_the_row_end_and_through_wide_characters() {
        use super::{AlacPoint, Column, Config, GridSize, Line, Processor, Term, wrapped_line};
        use alacritty_terminal::event::VoidListener;
        let mut term = Term::new(Config::default(), &GridSize { columns: 20, lines: 5 }, VoidListener);
        let mut parser: Processor = Processor::new();
        // Rows of 20: the sign-in link wraps onto row 1; the wiki link fills
        // row 2 and ends on row 3, where each of 東京 takes two cells.
        parser.advance(&mut term, "go https://example.com/sign-in?code=1234\r\nhttps://ja.wikipedia.org/wiki/東京 ok".as_bytes());
        let link = |line: i32, column: usize| {
            let (cells, at) = wrapped_line(term.grid(), AlacPoint::new(Line(line), Column(column)));
            url_at(&cells, at)
        };
        let sign_in = Some("https://example.com/sign-in?code=1234");
        assert_eq!(link(0, 5).as_deref(), sign_in);
        assert_eq!(link(1, 3).as_deref(), sign_in);
        let wiki = Some("https://ja.wikipedia.org/wiki/東京");
        assert_eq!(link(2, 0).as_deref(), wiki);
        // On the second cell of each wide character.
        assert_eq!(link(3, 11).as_deref(), wiki);
        assert_eq!(link(3, 13).as_deref(), wiki);
        assert_eq!(link(3, 16), None);
    }

    #[test]
    fn format_paste_normalizes_line_endings_and_strips_esc_when_bracketed() {
        assert_eq!(format_paste("a\r\nb\nc", false), "a\rb\rc");
        assert_eq!(format_paste("a\r\nb\nc", true), "\x1b[200~a\rb\rc\x1b[201~");
        assert_eq!(format_paste("a\x1b[201~evil\nb", true), "\x1b[200~a[201~evil\rb\x1b[201~");
    }

    #[test]
    fn format_unrun_command_handles_single_line_bracketed_and_non_bracketed() {
        assert_eq!(format_unrun_command("cargo test\r\n", true, "bash"), "cargo test");
        assert_eq!(format_unrun_command("cargo test\n", false, "pwsh"), "cargo test");
        assert_eq!(format_unrun_command("  \n\r", true, "bash"), "");

        let heredoc = "python - <<'PY'\nimport os\nprint(1)\nPY\n";
        assert_eq!(format_unrun_command(heredoc, true, "bash"), "\x1b[200~python - <<'PY'\rimport os\rprint(1)\rPY\x1b[201~");
        // Without bracketed paste: encoded on a single line so earlier lines cannot auto-run.
        let bash_fallback = format_unrun_command(heredoc, false, "bash");
        assert!(!bash_fallback.contains('\n') && !bash_fallback.contains('\r'), "{bash_fallback:?}");
        assert_eq!(bash_fallback, "eval $'python - <<\\'PY\\'\\nimport os\\nprint(1)\\nPY'");

        let sh_fallback = format_unrun_command("echo a\necho 'b'\n", false, "sh");
        assert!(!sh_fallback.contains('\n') && !sh_fallback.contains('\r'), "{sh_fallback:?}");
        assert_eq!(sh_fallback, "eval \"$(printf '%s\\n' 'echo a' 'echo '\\''b'\\''')\"");

        let pwsh_fallback = format_unrun_command("$x = 1\nWrite-Host $x\n", false, "pwsh");
        assert!(!pwsh_fallback.contains('\n') && !pwsh_fallback.contains('\r'), "{pwsh_fallback:?}");
        assert_eq!(pwsh_fallback, "Invoke-Expression (@('$x = 1', 'Write-Host $x') -join \"`n\")");
    }

    #[cfg(test)]
    fn run_pty_e2e(
        program: String,
        args: Vec<String>,
        shell_name: &str,
        command: &str,
        force_unbracketed: bool,
        expected_output: &[&str],
        forbidden_before_enter: &[(&str, usize)],
    ) {
        use std::time::{Duration, Instant};

        use super::{
            AlacEvent, AlacPoint, Column, Config, EventLoop, FairMutex, GridSize, Listener, Msg, Notifier, Term, TermMode, WindowSize, tty,
        };

        tty::setup_env();
        let grid_size = GridSize { columns: 240, lines: 30 };
        let options = tty::Options {
            shell: Some(tty::Shell::new(program, args)),
            working_directory: None,
            drain_on_exit: true,
            env: std::collections::HashMap::new(),
            #[cfg(windows)]
            escape_args: true,
        };
        let window_size =
            WindowSize { num_lines: grid_size.lines as u16, num_cols: grid_size.columns as u16, cell_width: 8, cell_height: 16 };
        let pty = tty::new(&options, window_size, 0).expect("spawn shell pty");

        let (events_tx, events_rx) = smol::channel::unbounded();
        let listener = Listener::new(events_tx);
        let term = std::sync::Arc::new(FairMutex::new(Term::new(Config::default(), &grid_size, listener.clone())));
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false).expect("pty event loop");
        let notifier = Notifier(event_loop.channel());
        let handle = event_loop.spawn();

        let screen_text = |term: &FairMutex<Term<Listener>>| -> String {
            let term = term.lock();
            let grid = term.grid();
            let (top, bottom, last) = (grid.topmost_line(), grid.bottommost_line(), grid.last_column());
            let mut out = String::new();
            let mut line = top;
            while line <= bottom {
                let row = term.bounds_to_string(AlacPoint::new(line, Column(0)), AlacPoint::new(line, last));
                let trimmed = row.trim_end();
                if !trimmed.is_empty() {
                    out.push_str(trimmed);
                    out.push('\n');
                }
                line += 1;
            }
            out
        };

        let drain_replies = || {
            while let Ok(event) = events_rx.try_recv() {
                if let AlacEvent::PtyWrite(reply) = event {
                    let _ = notifier.0.send(Msg::Input(reply.into_bytes().into()));
                }
            }
        };

        // Wait for shell startup (output + bracketed paste or quiet settle).
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut first_output: Option<Instant> = None;
        let mut bracketed_at: Option<Instant> = None;
        let mut last_wakeup = Instant::now();
        while Instant::now() < deadline {
            while let Ok(event) = events_rx.try_recv() {
                match event {
                    AlacEvent::Wakeup => {
                        last_wakeup = Instant::now();
                        let t = term.lock();
                        let has_text = t.grid().display_iter().any(|cell| !matches!(cell.c, ' ' | '\0'));
                        let bp = t.mode().contains(TermMode::BRACKETED_PASTE);
                        drop(t);
                        if has_text && first_output.is_none() {
                            first_output = Some(Instant::now());
                        }
                        if has_text && bp && bracketed_at.is_none() {
                            bracketed_at = Some(Instant::now());
                        }
                    }
                    AlacEvent::PtyWrite(reply) => {
                        let _ = notifier.0.send(Msg::Input(reply.into_bytes().into()));
                    }
                    _ => {}
                }
            }
            if let Some(at) = bracketed_at
                && (last_wakeup.elapsed() >= Duration::from_millis(120) || at.elapsed() >= Duration::from_millis(500))
            {
                break;
            }
            if let Some(at) = first_output
                && bracketed_at.is_none()
                && (last_wakeup.elapsed() >= Duration::from_millis(700) || at.elapsed() >= Duration::from_secs(3))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let bracketed = !force_unbracketed && term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let payload = format_unrun_command(command, bracketed, shell_name);
        let _ = notifier.0.send(Msg::Input(payload.into_bytes().into()));

        // Wait briefly and verify the command was typed/pasted but NOT executed yet.
        std::thread::sleep(Duration::from_millis(450));
        drain_replies();
        let before_enter = screen_text(&term);
        assert!(!before_enter.contains("200~"), "bracketed paste escape must not leak as text:\n{before_enter}");
        for &(needle, max_count) in forbidden_before_enter {
            assert!(
                before_enter.matches(needle).count() <= max_count,
                "multiline command must not auto-execute before Enter ({needle} appeared > {max_count} times):\n{before_enter}"
            );
        }

        // Now press Enter and wait for the multiline script to execute intact.
        let _ = notifier.0.send(Msg::Input(b"\r".as_slice().into()));
        let run_deadline = Instant::now() + Duration::from_secs(6);
        let mut after_enter = String::new();
        while Instant::now() < run_deadline {
            drain_replies();
            after_enter = screen_text(&term);
            if expected_output.iter().all(|needle| {
                after_enter.matches(needle).count() >= 2
                    || (forbidden_before_enter.iter().all(|&(f, max)| f != *needle || max == 0) && after_enter.contains(needle))
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }

        let _ = notifier.0.send(Msg::Input(b"exit\r".as_slice().into()));
        let _ = notifier.0.send(Msg::Shutdown);
        let _ = handle.join();

        for needle in expected_output {
            let min_count = forbidden_before_enter.iter().find(|&&(f, _)| f == *needle).map_or(1, |&(_, max)| max + 1);
            assert!(
                after_enter.matches(needle).count() >= min_count,
                "expected `{needle}` at least {min_count} time(s) after Enter:\n{after_enter}"
            );
        }
    }

    /// End-to-end PTY test: spawn a real interactive bash/sh shell (Git Bash on
    /// Windows, bash/sh elsewhere), inject a multiline heredoc unrun via
    /// `format_unrun_command`, assert it does not auto-run, then send Enter and
    /// assert both lines execute intact (both with bracketed paste and with the
    /// non-bracketed single-line fallback).
    #[test]
    fn e2e_pty_multiline_heredoc_stays_unrun_then_runs_cleanly_in_bash() {
        let Some(bash_program) = dove_os::shells::bash() else {
            return;
        };
        let program = bash_program.to_string_lossy().into_owned();
        let shell_name = bash_program.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "bash".into());
        let args = if dove_os::shells::MSYS { vec!["--login".into(), "-i".into()] } else { vec!["-i".into()] };
        // Compute output tokens via variable expansion so they never appear
        // verbatim in the echoed input (immune to prompt line-wrapping) while
        // still exercising multiline heredocs and embedded single quotes.
        let command = "v=DOVE\ncat <<EOF\n${v}_LINE_ONE 'quoted'\n${v}_LINE_TWO\nEOF\n";

        // 1. Live mode (bracketed paste when the shell enables it).
        run_pty_e2e(
            program.clone(),
            args.clone(),
            &shell_name,
            command,
            false,
            &["DOVE_LINE_ONE 'quoted'", "DOVE_LINE_TWO"],
            &[("DOVE_LINE_ONE 'quoted'", 0), ("DOVE_LINE_TWO", 0)],
        );

        // 2. Non-bracketed fallback (`eval $'...'` / `eval "$(printf ...)"`),
        // exercising legacy shells such as macOS `/bin/bash` 3.2 or `/bin/sh`.
        run_pty_e2e(
            program.clone(),
            args.clone(),
            &shell_name,
            command,
            true,
            &["DOVE_LINE_ONE 'quoted'", "DOVE_LINE_TWO"],
            &[("DOVE_LINE_ONE 'quoted'", 0), ("DOVE_LINE_TWO", 0)],
        );

        // 3. POSIX `sh` fallback (`eval "$(printf '%s\n' ...)"`) with single quotes.
        run_pty_e2e(
            program.clone(),
            args.clone(),
            "sh",
            command,
            true,
            &["DOVE_LINE_ONE 'quoted'", "DOVE_LINE_TWO"],
            &[("DOVE_LINE_ONE 'quoted'", 0), ("DOVE_LINE_TWO", 0)],
        );

        // 4. Real Python heredoc (matching agent-generated `python - <<'PY'` commands)
        // whenever a working python/python3 interpreter is installed (skipping
        // Windows Store `WindowsApps` app-execution stubs).
        let python = ["python3", "python"].into_iter().find(|bin| {
            std::process::Command::new(bin)
                .args(["-c", "print('ok')"])
                .output()
                .is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "ok")
        });
        if let Some(py) = python {
            let py_cmd = format!(
                "{py} - <<'PY'\nimport os, pathlib\nprint('DOVE_PY_' + 'HEREDOC_OK', bool(pathlib.Path(os.environ.get('TMPDIR') or '.')))\nPY\n"
            );
            run_pty_e2e(program, args, &shell_name, &py_cmd, false, &["DOVE_PY_HEREDOC_OK True"], &[("DOVE_PY_HEREDOC_OK True", 0)]);
        }
    }

    #[test]
    fn e2e_pty_multiline_command_stays_unrun_then_runs_cleanly_in_powershell() {
        let Some(pwsh_program) = dove_os::shells::powershell() else {
            return;
        };
        let program = pwsh_program.to_string_lossy().into_owned();
        let shell_name = pwsh_program.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "pwsh".into());
        let command = "$a = 'DOVE_PWSH'\nWrite-Output ($a + '_OK')\n";
        run_pty_e2e(
            program,
            vec!["-NoLogo".into(), "-NoProfile".into()],
            &shell_name,
            command,
            false,
            &["DOVE_PWSH_OK"],
            &[("DOVE_PWSH_OK", 0)],
        );
    }

    #[test]
    fn build_frame_merges_contiguous_runs_and_isolates_wide_glyphs() {
        use super::*;
        let grid_size = GridSize { columns: 40, lines: 4 };
        let (events_tx, _events_rx) = smol::channel::unbounded();
        let listener = Listener::new(events_tx);
        let term = Arc::new(FairMutex::new(Term::new(Config::default(), &grid_size, listener)));
        let mut parser: Processor = Processor::new();
        parser.advance(&mut *term.lock(), b"hello \x1b[1mworld\x1b[0m \xe4\xb8\xadab");
        let palette = bench_palette();
        let frame = build_frame_from_term(&term, &palette, grid_size, Geometry::default(), true, false, true, false, None);
        let row0 = &frame.rows[0];
        let texts: Vec<&str> = row0.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["hello", "world", "中", "ab"]);
        assert_eq!(row0[0].column, 0);
        assert_eq!(row0[0].end_column, 5);
        assert!(!row0[0].bold);
        assert_eq!(row0[1].column, 6);
        assert_eq!(row0[1].end_column, 11);
        assert!(row0[1].bold);
        assert_eq!(row0[2].column, 12);
        assert_eq!(row0[2].end_column, 14);
        assert!(row0[2].has_wide);
        assert_eq!(row0[3].column, 14);
        assert_eq!(row0[3].end_column, 16);
    }
}
