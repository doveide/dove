//! Vim's modal editing for a file pane's editor (the Vim keyboard preset).
//!
//! [`Vim`] is the state machine: a key and the editor's text and selection
//! in, an [`Outcome`] out (an edit, the selection to show, text for the
//! clipboard, a dove command). It owns no editor: `panes::file` feeds it the
//! keys of a focused file editor and applies what it answers.
//!
//! It covers normal, insert, visual and visual-line mode; counts; the
//! motions `h j k l w b e W B E 0 ^ $ gg G f t F T ; ,`; the operators
//! `d c y > <` with a motion, doubled, or on a visual selection; `x D C p P
//! i a I A o O u Ctrl+R`; `jk` out of insert mode; and a Space leader for
//! dove's own commands ([`NORMAL_LEADER`]). Yanks and deletes go to the
//! system clipboard, and `p` pastes from it.

mod motion;

use std::{ops::Range, time::Duration};

use gpui_kit::Keystroke;
use gpui_kit::component::input::{Rope, RopeExt as _};

use motion::{after, first_nonblank, last_row, line_end, line_start, next, prev, row_of};

/// How long a `j` typed in insert mode waits for the `k` of `jk`.
pub const JK_TIMEOUT: Duration = Duration::from_millis(300);
/// One level of indent: the file pane's editor indents with four spaces.
const SHIFT: &str = "    ";
const MAX_COUNT: usize = 9999;
/// Ctrl+H/J/K/L move between blocks where Ctrl isn't dove's own modifier
/// (elsewhere Ctrl+K is the palette).
const PANE_KEYS: bool = cfg!(target_os = "macos");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "V-LINE",
        }
    }
}

/// A keystroke as Vim reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A typed character, Shift applied (`G`, `$`).
    Char(char),
    Ctrl(char),
    Escape,
    Enter,
    Backspace,
    Delete,
    Tab,
    /// Not Vim's: arrows, function keys, Cmd and Alt chords.
    Other,
}

impl Key {
    pub fn of(keystroke: &Keystroke) -> Self {
        let modifiers = keystroke.modifiers;
        if modifiers.platform || modifiers.alt || modifiers.function {
            return Key::Other;
        }
        let key = keystroke.key.as_str();
        if modifiers.control {
            let mut chars = key.chars();
            return match (chars.next(), chars.next()) {
                (Some('['), None) if !modifiers.shift => Key::Escape,
                (Some(c), None) if !modifiers.shift => Key::Ctrl(c),
                _ => Key::Other,
            };
        }
        match key {
            "escape" => Key::Escape,
            "enter" => Key::Enter,
            "backspace" => Key::Backspace,
            "delete" => Key::Delete,
            "tab" if !modifiers.shift => Key::Tab,
            "space" => Key::Char(' '),
            _ => {
                let mut chars = keystroke.key_char.as_deref().unwrap_or(key).chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if !c.is_control() => {
                        // A keystroke without its character names the key: Shift+g.
                        let shifted = modifiers.shift && keystroke.key_char.is_none();
                        Key::Char(if shifted { c.to_ascii_uppercase() } else { c })
                    }
                    _ => Key::Other,
                }
            }
        }
    }
}

/// A dove command a key runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Save,
    FileFinder,
    CopyPath,
    CopyRelativePath,
    FindReferences,
    QuickFix,
    ToggleExplorer,
    ToggleTerminal,
    ToggleGitPanel,
    AskAgent,
    Search,
    NextTab,
    PreviousTab,
    FocusLeft,
    FocusDown,
    FocusUp,
    FocusRight,
}

#[derive(Clone, Copy)]
enum Leader {
    Run(Command),
    /// Copy the whole file, as lines.
    YankBuffer,
    /// Every line, in visual-line mode.
    SelectAll,
}

/// What follows Space in normal mode. No sequence starts another.
const NORMAL_LEADER: &[(&str, Leader)] = &[
    ("s", Leader::Run(Command::Save)),
    ("q", Leader::Run(Command::Save)),
    ("S", Leader::Run(Command::Save)),
    ("ff", Leader::Run(Command::FileFinder)),
    ("fb", Leader::Run(Command::FileFinder)),
    ("e", Leader::Run(Command::FileFinder)),
    ("yf", Leader::Run(Command::CopyPath)),
    ("yr", Leader::Run(Command::CopyRelativePath)),
    ("yg", Leader::YankBuffer),
    ("ya", Leader::YankBuffer),
    ("va", Leader::SelectAll),
    ("gr", Leader::Run(Command::FindReferences)),
    ("fd", Leader::Run(Command::FindReferences)),
    ("la", Leader::Run(Command::QuickFix)),
    ("b", Leader::Run(Command::ToggleExplorer)),
    (".", Leader::Run(Command::ToggleTerminal)),
    ("gv", Leader::Run(Command::ToggleGitPanel)),
];

/// What follows Space in the visual modes.
const VISUAL_LEADER: &[(&str, Leader)] = &[("as", Leader::Run(Command::AskAgent))];

/// Replace `range` of the text with `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    Undo(usize),
    Redo(usize),
}

/// The editor as a key finds it.
pub struct View<'a> {
    pub text: &'a Rope,
    pub selection: Range<usize>,
    /// The selection's caret is at its start.
    pub reversed: bool,
}

/// What a key does, in the order to apply it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The key is Vim's: it goes no further. Otherwise the editor gets it
    /// (after the rest of this is applied).
    pub handled: bool,
    pub edit: Option<Edit>,
    /// Undo or redo this many times, then rest the cursor ([`rest`]).
    pub history: Option<History>,
    /// The selection after the edit, and whether its caret is at its start.
    /// `None` leaves the editor's.
    pub selection: Option<(Range<usize>, bool)>,
    /// Text for the system clipboard.
    pub yank: Option<String>,
    pub command: Option<Command>,
    /// A `j` is held back for `jk`: call [`Vim::flush`] after [`JK_TIMEOUT`].
    pub wait: bool,
}

impl Outcome {
    fn taken() -> Self {
        Self { handled: true, ..Self::default() }
    }

    fn at(cursor: usize) -> Self {
        Self::showing((cursor..cursor, false))
    }

    fn showing(selection: (Range<usize>, bool)) -> Self {
        Self { handled: true, selection: Some(selection), ..Self::default() }
    }

    fn edited(range: Range<usize>, text: String, cursor: usize) -> Self {
        Self { edit: Some(Edit { range, text }), ..Self::at(cursor) }
    }

    fn command(command: Command) -> Self {
        Self { handled: true, command: Some(command), ..Self::default() }
    }
}

/// Where the cursor rests in normal mode: `offset`, or its line's last
/// character when it is past it.
pub fn rest(text: &Rope, offset: usize) -> usize {
    motion::rest(text, offset)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
}

impl Operator {
    fn of(key: char) -> Option<Self> {
        Some(match key {
            'd' => Operator::Delete,
            'c' => Operator::Change,
            'y' => Operator::Yank,
            '>' => Operator::Indent,
            '<' => Operator::Outdent,
            _ => return None,
        })
    }

    fn key(self) -> char {
        match self {
            Operator::Delete => 'd',
            Operator::Change => 'c',
            Operator::Yank => 'y',
            Operator::Indent => '>',
            Operator::Outdent => '<',
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Up to the target.
    Exclusive,
    /// Through the target's character.
    Inclusive,
    /// The whole lines from the cursor's to the target's.
    Linewise,
}

#[derive(Clone, Copy)]
struct Target {
    offset: usize,
    kind: Kind,
}

#[derive(Clone, Copy)]
struct Find {
    forward: bool,
    till: bool,
    target: char,
}

#[derive(Default)]
enum Pending {
    #[default]
    None,
    /// `g`, waiting for the `g` of `gg`.
    G,
    /// `f`, `t`, `F` or `T`, waiting for its character.
    Find { forward: bool, till: bool },
    /// Space and what followed it so far.
    Leader(String),
}

#[derive(Default)]
pub struct Vim {
    mode: Mode,
    /// The visual selection: where it started and the character it reaches.
    anchor: usize,
    head: usize,
    /// The selection last asked for. Finding another one in a visual mode
    /// means the pointer made it.
    shown: Option<(Range<usize>, bool)>,
    count: Option<usize>,
    /// The operator waiting for its motion, with the count typed before it.
    operator: Option<(Operator, Option<usize>)>,
    pending: Pending,
    /// The last yank or delete, and whether it is whole lines.
    register: Option<(String, bool)>,
    last_find: Option<Find>,
    /// The column `j` and `k` keep, with the cursor they left.
    goal: Option<(usize, usize)>,
    /// Insert mode holds a typed `j` back until the next key.
    held_j: bool,
}

impl Vim {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Back to normal mode with nothing pending; the register stays.
    pub fn reset(&mut self) {
        *self = Self { register: self.register.take(), ..Self::default() };
    }

    /// The selection the editor shows after an [`Outcome`] was applied.
    pub fn showed(&mut self, selection: Range<usize>, reversed: bool) {
        self.shown = Some((selection, reversed));
    }

    /// `key` pressed in the editor `view` shows. `clipboard` reads the
    /// system clipboard's text.
    pub fn key(&mut self, key: Key, view: &View<'_>, clipboard: &dyn Fn() -> Option<String>) -> Outcome {
        self.sync(view);
        let outcome = match self.mode {
            Mode::Insert => self.insert_key(key, view),
            Mode::Normal | Mode::Visual | Mode::VisualLine => self.command_key(key, view, clipboard),
        };
        if let Some(selection) = &outcome.selection {
            self.shown = Some(selection.clone());
        }
        outcome
    }

    /// Type the `j` held back for `jk`, when no key followed it in time.
    pub fn flush(&mut self, view: &View<'_>) -> Outcome {
        if !std::mem::take(&mut self.held_j) {
            return Outcome::default();
        }
        let cursor = view.selection.start + 1;
        Outcome { handled: false, ..Outcome::edited(view.selection.clone(), "j".into(), cursor) }
    }

    /// Take up a selection the pointer made or cleared.
    fn sync(&mut self, view: &View<'_>) {
        let adopt = |vim: &mut Self| {
            let last = prev(view.text, view.selection.end).max(view.selection.start);
            (vim.anchor, vim.head) =
                if view.reversed { (last, view.selection.start) } else { (view.selection.start, last) };
            vim.mode = Mode::Visual;
            vim.clear();
        };
        match self.mode {
            Mode::Insert => {}
            Mode::Normal if view.selection.is_empty() => {}
            Mode::Normal => adopt(self),
            Mode::Visual | Mode::VisualLine => {
                let unchanged = self
                    .shown
                    .as_ref()
                    .is_some_and(|(range, reversed)| *range == view.selection && *reversed == view.reversed);
                if unchanged {
                } else if view.selection.is_empty() {
                    self.mode = Mode::Normal;
                    self.clear();
                } else {
                    adopt(self);
                }
            }
        }
    }

    fn clear(&mut self) {
        self.pending = Pending::None;
        self.count = None;
        self.operator = None;
    }

    /// The typed count: the operator's times the motion's.
    fn take_count(&mut self) -> Option<usize> {
        let operator = self.operator.as_mut().and_then(|(_, count)| count.take());
        match (operator, self.count.take()) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(1).saturating_mul(b.unwrap_or(1)).min(MAX_COUNT)),
        }
    }

    fn insert_key(&mut self, key: Key, view: &View<'_>) -> Outcome {
        let text = view.text;
        let start = view.selection.start;
        // A held `j` is typed after all, unless `k` follows it.
        let held = std::mem::take(&mut self.held_j);
        let typed_j = |outcome: Outcome| {
            if !held {
                return outcome;
            }
            let selection = outcome.selection.clone().or(Some((start + 1..start + 1, false)));
            Outcome { edit: Some(Edit { range: view.selection.clone(), text: "j".into() }), selection, ..outcome }
        };
        let leave = |vim: &mut Self, cursor: usize| {
            vim.mode = Mode::Normal;
            vim.clear();
            (cursor..cursor, false)
        };
        match key {
            Key::Char('k') if held => {
                let cursor = prev(text, start).max(line_start(text, row_of(text, start)));
                Outcome::showing(leave(self, cursor))
            }
            Key::Char('j') => {
                self.held_j = true;
                typed_j(Outcome { wait: true, ..Outcome::taken() })
            }
            // Not handled: the editor closes its menus on it too.
            Key::Escape => {
                // Onto the character typed last (the `j`, when one was held).
                let cursor = if held {
                    start
                } else {
                    let head = if view.reversed { start } else { view.selection.end };
                    prev(text, head).max(line_start(text, row_of(text, head)))
                };
                let selection = Some(leave(self, cursor));
                typed_j(Outcome { selection, ..Outcome::default() })
            }
            _ => typed_j(Outcome::default()),
        }
    }

    /// A key in normal or a visual mode.
    fn command_key(&mut self, key: Key, view: &View<'_>, clipboard: &dyn Fn() -> Option<String>) -> Outcome {
        let text = view.text;
        let visual = self.mode != Mode::Normal;
        let cursor = if visual { self.head } else { view.selection.start };

        let c = match key {
            Key::Char(c) => c,
            _ => {
                self.pending = Pending::None;
                match key {
                    Key::Enter => '+',
                    Key::Backspace if visual => '<',
                    Key::Backspace => 'h',
                    Key::Tab if visual => '>',
                    Key::Delete => 'x',
                    Key::Tab => {
                        self.clear();
                        return Outcome::taken();
                    }
                    // Not handled: the editor closes what it has open.
                    Key::Escape => {
                        self.clear();
                        let selection = visual.then(|| self.leave_visual(text, cursor));
                        return Outcome { selection, ..Outcome::default() };
                    }
                    Key::Ctrl('r') if !visual => {
                        let count = self.take_count().unwrap_or(1);
                        self.clear();
                        return Outcome { history: Some(History::Redo(count)), ..Outcome::taken() };
                    }
                    Key::Ctrl(c @ ('h' | 'j' | 'k' | 'l')) if PANE_KEYS => {
                        self.clear();
                        return Outcome::command(match c {
                            'h' => Command::FocusLeft,
                            'j' => Command::FocusDown,
                            'k' => Command::FocusUp,
                            _ => Command::FocusRight,
                        });
                    }
                    _ => {
                        self.clear();
                        return Outcome::default();
                    }
                }
            }
        };

        match std::mem::take(&mut self.pending) {
            Pending::None => {}
            Pending::Find { forward, till } => {
                self.last_find = Some(Find { forward, till, target: c });
                let count = self.take_count().unwrap_or(1);
                let target = motion::find(text, cursor, c, forward, till, count).map(|offset| find_target(offset, forward));
                return self.moved(text, cursor, target);
            }
            Pending::G => {
                if c != 'g' {
                    self.clear();
                    return Outcome::taken();
                }
                let row = self.take_count().map_or(0, |count| count - 1).min(last_row(text));
                let target = Target { offset: first_nonblank(text, row), kind: Kind::Linewise };
                return self.moved(text, cursor, Some(target));
            }
            Pending::Leader(keys) => return self.leader(keys, c, text),
        }

        if c.is_ascii_digit() && (c != '0' || self.count.is_some()) {
            let digit = c as usize - '0' as usize;
            self.count = Some((self.count.unwrap_or(0) * 10 + digit).min(MAX_COUNT));
            return Outcome::taken();
        }

        // `dd`, `cc`, `yy`, `>>`, `<<`: the cursor's line and the count's after it.
        if let Some((operator, _)) = self.operator
            && c == operator.key()
        {
            let count = self.take_count().unwrap_or(1);
            self.operator = None;
            let row = row_of(text, cursor);
            let last = (row + count - 1).min(last_row(text).max(row));
            return self.operate_lines(operator, text, row, last, cursor);
        }

        match c {
            'g' => {
                self.pending = Pending::G;
                return Outcome::taken();
            }
            'f' | 't' | 'F' | 'T' => {
                self.pending = Pending::Find { forward: c.is_ascii_lowercase(), till: c.eq_ignore_ascii_case(&'t') };
                return Outcome::taken();
            }
            _ => {}
        }
        if "hjklwbeWBE0^$G+;,".contains(c) {
            let target = self.motion(c, text, cursor);
            return self.moved(text, cursor, target);
        }

        if visual {
            return self.visual_command(c, text, clipboard);
        }
        if self.operator.is_some() {
            // Not a motion: the operator is dropped.
            self.clear();
            return Outcome::taken();
        }
        if let Some(operator) = Operator::of(c) {
            self.operator = Some((operator, self.count.take()));
            return Outcome::taken();
        }

        let count = self.count.take().unwrap_or(1);
        let row = row_of(text, cursor);
        let end = line_end(text, row);
        match c {
            'x' => {
                let mut to = cursor;
                for _ in 0..count {
                    if to >= end {
                        break;
                    }
                    to = next(text, to);
                }
                self.operate_chars(Operator::Delete, text, cursor..to)
            }
            'D' => self.operate_chars(Operator::Delete, text, cursor..end),
            'C' => self.operate_chars(Operator::Change, text, cursor..end),
            'i' => self.insert_at(cursor),
            'a' => self.insert_at(next(text, cursor).min(end)),
            'I' => self.insert_at(first_nonblank(text, row)),
            'A' => self.insert_at(end),
            'o' => {
                let indent = indent_of(text, row);
                self.mode = Mode::Insert;
                Outcome::edited(end..end, format!("\n{indent}"), end + 1 + indent.len())
            }
            'O' => {
                let indent = indent_of(text, row);
                let start = line_start(text, row);
                self.mode = Mode::Insert;
                Outcome::edited(start..start, format!("{indent}\n"), start + indent.len())
            }
            'p' | 'P' => self.paste(text, cursor, c == 'P', count, clipboard),
            'u' => Outcome { history: Some(History::Undo(count)), ..Outcome::taken() },
            'v' | 'V' => {
                self.mode = if c == 'v' { Mode::Visual } else { Mode::VisualLine };
                (self.anchor, self.head) = (cursor, cursor);
                Outcome::showing(self.visual_selection(text))
            }
            '/' => Outcome::command(Command::Search),
            'H' => Outcome::command(Command::PreviousTab),
            'L' => Outcome::command(Command::NextTab),
            ' ' => {
                self.pending = Pending::Leader(String::new());
                Outcome::taken()
            }
            _ => Outcome::taken(),
        }
    }

    /// Where the motion `c` lands from `cursor`; `None` when it can't move.
    fn motion(&mut self, c: char, text: &Rope, cursor: usize) -> Option<Target> {
        let typed = self.take_count();
        let count = typed.unwrap_or(1);
        let operator = self.operator.map(|(operator, _)| operator);
        let row = row_of(text, cursor);
        let last = last_row(text).max(row);
        let big = c.is_ascii_uppercase();
        let exclusive = |offset| Some(Target { offset, kind: Kind::Exclusive });
        let inclusive = |offset| Some(Target { offset, kind: Kind::Inclusive });
        let linewise = |offset| Some(Target { offset, kind: Kind::Linewise });

        if matches!(c, 'j' | 'k') {
            let to = if c == 'k' { row.saturating_sub(count) } else { (row + count).min(last) };
            if to == row {
                return None;
            }
            let column = match self.goal {
                Some((at, column)) if at == cursor => column,
                _ => motion::column(text, cursor),
            };
            let offset = motion::at_column(text, to, column);
            self.goal = Some((offset, column));
            return linewise(offset);
        }
        self.goal = None;

        match c {
            'h' => {
                let start = line_start(text, row);
                let mut offset = cursor;
                for _ in 0..count {
                    if offset <= start {
                        break;
                    }
                    offset = prev(text, offset);
                }
                exclusive(offset)
            }
            'l' => {
                let end = line_end(text, row);
                let mut offset = cursor;
                for _ in 0..count {
                    if offset >= end {
                        break;
                    }
                    offset = next(text, offset);
                }
                exclusive(offset)
            }
            '+' => {
                let to = (row + count).min(last);
                (to != row).then(|| Target { offset: first_nonblank(text, to), kind: Kind::Linewise })
            }
            // `cw` on a word changes to the word's end, not to the next word.
            'w' | 'W' if operator == Some(Operator::Change) && after(text, cursor).is_some_and(|c| !c.is_whitespace()) => {
                let mut offset = motion::word_end(text, cursor, big, true);
                for _ in 1..count {
                    offset = motion::word_end(text, offset, big, false);
                }
                inclusive(offset)
            }
            'w' | 'W' => {
                let mut offset = cursor;
                for step in 0..count {
                    let to = motion::word_forward(text, offset, big);
                    // An operator's last word ends with its line: `dw` on a
                    // line's last word leaves the line break.
                    let end = line_end(text, row_of(text, offset));
                    if operator.is_some() && step + 1 == count && to > end && end > offset {
                        offset = end;
                        break;
                    }
                    offset = to;
                }
                exclusive(offset)
            }
            'b' | 'B' => {
                let mut offset = cursor;
                for _ in 0..count {
                    offset = motion::word_backward(text, offset, big);
                }
                exclusive(offset)
            }
            'e' | 'E' => {
                let mut offset = cursor;
                for _ in 0..count {
                    offset = motion::word_end(text, offset, big, false);
                }
                inclusive(offset)
            }
            '0' => exclusive(line_start(text, row)),
            '^' => exclusive(first_nonblank(text, row)),
            '$' => inclusive(motion::last_char(text, (row + count - 1).min(last))),
            'G' => linewise(first_nonblank(text, typed.map_or(last, |count| (count - 1).min(last)))),
            ';' | ',' => {
                let find = self.last_find?;
                let forward = find.forward == (c == ';');
                motion::find(text, cursor, find.target, forward, find.till, count).map(|offset| find_target(offset, forward))
            }
            _ => None,
        }
    }

    /// Move to `target`, or run the waiting operator from `cursor` to it.
    fn moved(&mut self, text: &Rope, cursor: usize, target: Option<Target>) -> Outcome {
        let operator = self.operator.take().map(|(operator, _)| operator);
        self.count = None;
        let Some(target) = target else {
            return Outcome::taken();
        };
        let Some(operator) = operator else {
            let offset = rest(text, target.offset);
            if self.mode == Mode::Normal {
                return Outcome::at(offset);
            }
            self.head = offset;
            return Outcome::showing(self.visual_selection(text));
        };
        let (start, mut end) = (cursor.min(target.offset), cursor.max(target.offset));
        match target.kind {
            Kind::Linewise => self.operate_lines(operator, text, row_of(text, start), row_of(text, end), start),
            kind => {
                if kind == Kind::Inclusive && !matches!(after(text, end), None | Some('\n')) {
                    end = next(text, end);
                }
                self.operate_chars(operator, text, start..end)
            }
        }
    }

    fn insert_at(&mut self, cursor: usize) -> Outcome {
        self.mode = Mode::Insert;
        Outcome::at(cursor)
    }

    /// Leave a visual mode with the cursor at `cursor`.
    fn leave_visual(&mut self, text: &Rope, cursor: usize) -> (Range<usize>, bool) {
        self.mode = Mode::Normal;
        let cursor = rest(text, cursor);
        (cursor..cursor, false)
    }

    /// The selection a visual mode shows: through the character at its far
    /// end, or its whole lines.
    fn visual_selection(&self, text: &Rope) -> (Range<usize>, bool) {
        let (low, high) = (self.anchor.min(self.head), self.anchor.max(self.head));
        let range = if self.mode == Mode::VisualLine {
            let end = line_end(text, row_of(text, high));
            line_start(text, row_of(text, low))..end + usize::from(end < text.len())
        } else {
            low..next(text, high)
        };
        (range, self.head < self.anchor)
    }

    fn visual_command(&mut self, c: char, text: &Rope, clipboard: &dyn Fn() -> Option<String>) -> Outcome {
        self.count = None;
        let (low, high) = (self.anchor.min(self.head), self.anchor.max(self.head));
        let lines = self.mode == Mode::VisualLine;
        let operator = match c {
            'x' => Some(Operator::Delete),
            's' => Some(Operator::Change),
            c => Operator::of(c),
        };
        if let Some(operator) = operator {
            return if lines || matches!(operator, Operator::Indent | Operator::Outdent) {
                self.operate_lines(operator, text, row_of(text, low), row_of(text, high), low)
            } else {
                self.operate_chars(operator, text, low..next(text, high))
            };
        }
        match c {
            'o' => {
                std::mem::swap(&mut self.anchor, &mut self.head);
                Outcome::showing(self.visual_selection(text))
            }
            'v' | 'V' => {
                let mode = if c == 'v' { Mode::Visual } else { Mode::VisualLine };
                if self.mode == mode {
                    return Outcome::showing(self.leave_visual(text, self.head));
                }
                self.mode = mode;
                Outcome::showing(self.visual_selection(text))
            }
            // Over the selection; the register keeps what it had.
            'p' | 'P' => {
                let Some((content, _)) = self.pasted(clipboard) else {
                    return Outcome::taken();
                };
                let range = if lines {
                    line_start(text, row_of(text, low))..line_end(text, row_of(text, high))
                } else {
                    low..next(text, high)
                };
                let content = content.strip_suffix('\n').unwrap_or(&content).to_owned();
                let mut edited = text.clone();
                edited.replace(range.clone(), &content);
                self.mode = Mode::Normal;
                Outcome::edited(range.clone(), content, rest(&edited, range.start))
            }
            ' ' => {
                self.pending = Pending::Leader(String::new());
                Outcome::taken()
            }
            _ => Outcome::taken(),
        }
    }

    /// `operator` on the characters of `range`.
    fn operate_chars(&mut self, operator: Operator, text: &Rope, range: Range<usize>) -> Outcome {
        if matches!(operator, Operator::Indent | Operator::Outdent) {
            let last = if range.is_empty() { range.start } else { prev(text, range.end) };
            return self.operate_lines(operator, text, row_of(text, range.start), row_of(text, last), range.start);
        }
        let start = range.start;
        if range.is_empty() {
            self.mode = if operator == Operator::Change { Mode::Insert } else { Mode::Normal };
            return Outcome::at(if operator == Operator::Change { start } else { rest(text, start) });
        }
        let removed = text.slice(range.clone()).to_string();
        self.register = Some((removed.clone(), false));
        let outcome = match operator {
            Operator::Yank => {
                self.mode = Mode::Normal;
                Outcome::at(rest(text, start))
            }
            Operator::Change => {
                self.mode = Mode::Insert;
                Outcome::edited(range, String::new(), start)
            }
            _ => {
                self.mode = Mode::Normal;
                let mut edited = text.clone();
                edited.replace(range.clone(), "");
                Outcome::edited(range, String::new(), rest(&edited, start))
            }
        };
        Outcome { yank: Some(removed), ..outcome }
    }

    /// `operator` on the rows `first..=last`. A yank leaves the cursor at
    /// `cursor`.
    fn operate_lines(&mut self, operator: Operator, text: &Rope, first: usize, last: usize, cursor: usize) -> Outcome {
        let (start, end) = (line_start(text, first), line_end(text, last));
        let block = text.slice(start..end).to_string();
        self.mode = if operator == Operator::Change { Mode::Insert } else { Mode::Normal };
        if matches!(operator, Operator::Indent | Operator::Outdent) {
            let shifted = shift(&block, operator == Operator::Outdent);
            if shifted == block {
                return Outcome::at(rest(text, first_nonblank(text, first)));
            }
            let mut edited = text.clone();
            edited.replace(start..end, &shifted);
            let cursor = rest(&edited, first_nonblank(&edited, first));
            return Outcome::edited(start..end, shifted, cursor);
        }
        let outcome = match operator {
            Operator::Yank => Outcome::at(rest(text, cursor)),
            // The lines' text goes; their first keeps its indent.
            Operator::Change => {
                let indent = indent_of(text, first);
                let cursor = start + indent.len();
                Outcome::edited(start..end, indent, cursor)
            }
            // The lines go with a line break: the one after them, or for the
            // file's last lines the one before.
            _ => {
                let range = if end < text.len() { start..end + 1 } else { prev(text, start)..end };
                let mut edited = text.clone();
                edited.replace(range.clone(), "");
                let row = first.min(last_row(&edited));
                let cursor = rest(&edited, first_nonblank(&edited, row));
                Outcome::edited(range, String::new(), cursor)
            }
        };
        let mut yanked = block;
        yanked.push('\n');
        self.register = Some((yanked.clone(), true));
        Outcome { yank: Some(yanked), ..outcome }
    }

    /// What `p` pastes and whether it is whole lines: the system clipboard,
    /// which is lines when it still holds this pane's last linewise yank.
    fn pasted(&self, clipboard: &dyn Fn() -> Option<String>) -> Option<(String, bool)> {
        let Some(mut clip) = clipboard() else {
            return self.register.clone();
        };
        if clip.contains('\r') {
            clip = clip.replace("\r\n", "\n");
        }
        let linewise = self.register.as_ref().is_some_and(|(text, linewise)| *linewise && *text == clip);
        Some((clip, linewise))
    }

    fn paste(
        &mut self,
        text: &Rope,
        cursor: usize,
        before: bool,
        count: usize,
        clipboard: &dyn Fn() -> Option<String>,
    ) -> Outcome {
        let Some((content, linewise)) = self.pasted(clipboard).filter(|(content, _)| !content.is_empty()) else {
            return Outcome::taken();
        };
        let row = row_of(text, cursor);
        if linewise {
            let body = content.strip_suffix('\n').unwrap_or(&content);
            let mut lines = String::with_capacity((body.len() + 1) * count);
            for ix in 0..count {
                if ix > 0 {
                    lines.push('\n');
                }
                lines.push_str(body);
            }
            let (at, inserted, landing) = if before {
                lines.push('\n');
                (line_start(text, row), lines, row)
            } else {
                lines.insert(0, '\n');
                (line_end(text, row), lines, row + 1)
            };
            let mut edited = text.clone();
            edited.replace(at..at, &inserted);
            let cursor = rest(&edited, first_nonblank(&edited, landing));
            return Outcome::edited(at..at, inserted, cursor);
        }
        let on_character = !matches!(after(text, cursor), None | Some('\n'));
        let at = if before || !on_character { cursor } else { next(text, cursor) };
        let inserted = content.repeat(count);
        // Onto the pasted text's last character; its start when it has lines.
        let cursor = if inserted.contains('\n') {
            at
        } else {
            at + inserted.len() - inserted.chars().next_back().map_or(0, char::len_utf8)
        };
        Outcome::edited(at..at, inserted, cursor)
    }

    /// `c` after Space and `keys`.
    fn leader(&mut self, mut keys: String, c: char, text: &Rope) -> Outcome {
        keys.push(c);
        self.count = None;
        let table = if self.mode == Mode::Normal { NORMAL_LEADER } else { VISUAL_LEADER };
        let Some((_, action)) = table.iter().find(|(sequence, _)| *sequence == keys) else {
            if table.iter().any(|(sequence, _)| sequence.starts_with(keys.as_str())) {
                self.pending = Pending::Leader(keys);
            }
            return Outcome::taken();
        };
        match *action {
            Leader::Run(command) => Outcome::command(command),
            Leader::YankBuffer => {
                let mut all = text.to_string();
                if !all.ends_with('\n') {
                    all.push('\n');
                }
                self.register = Some((all.clone(), true));
                Outcome { yank: Some(all), ..Outcome::taken() }
            }
            Leader::SelectAll => {
                self.mode = Mode::VisualLine;
                (self.anchor, self.head) = (0, line_start(text, last_row(text)));
                Outcome::showing(self.visual_selection(text))
            }
        }
    }
}

fn find_target(offset: usize, forward: bool) -> Target {
    Target { offset, kind: if forward { Kind::Inclusive } else { Kind::Exclusive } }
}

/// The blanks `row` starts with.
fn indent_of(text: &Rope, row: usize) -> String {
    text.slice(line_start(text, row)..first_nonblank(text, row)).to_string()
}

/// `block`'s lines one level of indent deeper, or shallower. Empty lines
/// stay empty.
fn shift(block: &str, outdent: bool) -> String {
    let mut out = String::with_capacity(block.len() + SHIFT.len());
    for (ix, line) in block.split('\n').enumerate() {
        if ix > 0 {
            out.push('\n');
        }
        if outdent {
            let line = line.strip_prefix('\t').unwrap_or_else(|| {
                let spaces = line.bytes().take(SHIFT.len()).take_while(|byte| *byte == b' ').count();
                &line[spaces..]
            });
            out.push_str(line);
        } else {
            if !line.is_empty() {
                out.push_str(SHIFT);
            }
            out.push_str(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An editor as the file pane drives it: the text, its selection and
    /// the system clipboard.
    struct Pane {
        vim: Vim,
        text: Rope,
        selection: Range<usize>,
        reversed: bool,
        clipboard: Option<String>,
        commands: Vec<Command>,
        history: Vec<History>,
    }

    impl Pane {
        /// `|` in `marked` is the cursor.
        fn new(marked: &str) -> Self {
            let cursor = marked.find('|').expect("a | for the cursor");
            Self {
                vim: Vim::default(),
                text: Rope::from(marked.replacen('|', "", 1).as_str()),
                selection: cursor..cursor,
                reversed: false,
                clipboard: None,
                commands: Vec::new(),
                history: Vec::new(),
            }
        }

        fn apply(&mut self, outcome: Outcome) -> bool {
            if let Some(edit) = outcome.edit {
                self.text.replace(edit.range, &edit.text);
            }
            if let Some((range, reversed)) = outcome.selection {
                (self.selection, self.reversed) = (range, reversed);
            }
            if let Some(text) = outcome.yank {
                self.clipboard = Some(text);
            }
            self.commands.extend(outcome.command);
            self.history.extend(outcome.history);
            outcome.handled
        }

        /// Press `keys`: `<esc>`, `<cr>`, `<bs>`, `<tab>` and `<c-r>` are
        /// those keys. A character Vim leaves alone is typed, as the editor
        /// would.
        fn keys(mut self, keys: &str) -> Self {
            let mut left = keys;
            while let Some(c) = left.chars().next() {
                let named = (c == '<').then(|| left.find('>')).flatten();
                let key = match named {
                    Some(end) => {
                        let key = match &left[1..end] {
                            "esc" => Key::Escape,
                            "cr" => Key::Enter,
                            "bs" => Key::Backspace,
                            "tab" => Key::Tab,
                            "c-r" => Key::Ctrl('r'),
                            other => panic!("no key <{other}>"),
                        };
                        left = &left[end + 1..];
                        key
                    }
                    None => {
                        left = &left[c.len_utf8()..];
                        Key::Char(c)
                    }
                };
                let outcome = {
                    let view = View { text: &self.text, selection: self.selection.clone(), reversed: self.reversed };
                    let clipboard = self.clipboard.clone();
                    self.vim.key(key, &view, &|| clipboard.clone())
                };
                if !self.apply(outcome)
                    && let Key::Char(c) = key
                {
                    self.text.replace(self.selection.clone(), c.encode_utf8(&mut [0; 4]));
                    let cursor = self.selection.start + c.len_utf8();
                    self.selection = cursor..cursor;
                }
            }
            self
        }

        /// The text with `|` at the cursor, or `[` `]` around the selection.
        fn shown(&self) -> String {
            let mut text = self.text.to_string();
            if self.selection.is_empty() {
                text.insert(self.selection.start, '|');
            } else {
                text.insert(self.selection.end, ']');
                text.insert(self.selection.start, '[');
            }
            text
        }
    }

    fn run(marked: &str, keys: &str) -> String {
        Pane::new(marked).keys(keys).shown()
    }

    #[test]
    fn word_motions_stop_at_punctuation_and_empty_lines() {
        assert_eq!(run("|foo.bar baz", "w"), "foo|.bar baz");
        assert_eq!(run("|foo.bar baz", "3w"), "foo.bar |baz");
        assert_eq!(run("|foo.bar baz", "W"), "foo.bar |baz");
        assert_eq!(run("on|e\n\n  two", "w"), "one\n|\n  two");
        assert_eq!(run("on|e\n\n  two", "ww"), "one\n\n  |two");
        assert_eq!(run("one tw|o", "b"), "one |two");
        assert_eq!(run("one\n\n|two", "b"), "one\n|\ntwo");
        assert_eq!(run("|one two", "e"), "on|e two");
        assert_eq!(run("|one two", "ee"), "one tw|o");
    }

    #[test]
    fn line_motions() {
        assert_eq!(run("  foo |bar", "0"), "|  foo bar");
        assert_eq!(run("  foo |bar", "^"), "  |foo bar");
        assert_eq!(run("  |foo bar", "$"), "  foo ba|r");
        assert_eq!(run("a\nb\n|c\n", "gg"), "|a\nb\nc\n");
        // The row after the final line break is not a line.
        assert_eq!(run("|a\nb\nc\n", "G"), "a\nb\n|c\n");
        assert_eq!(run("|a\nb\nc\n", "2G"), "a\n|b\nc\n");
    }

    #[test]
    fn j_and_k_keep_the_column_across_a_short_line() {
        assert_eq!(run("abcd|ef\nab\nabcdef", "j"), "abcdef\na|b\nabcdef");
        assert_eq!(run("abcd|ef\nab\nabcdef", "jj"), "abcdef\nab\nabcd|ef");
        assert_eq!(run("abcdef\nab\nabcd|ef", "2k"), "abcd|ef\nab\nabcdef");
    }

    #[test]
    fn find_on_the_line_and_repeat() {
        assert_eq!(run("|a,b,c", "f,"), "a|,b,c");
        assert_eq!(run("|a,b,c", "f,;"), "a,b|,c");
        assert_eq!(run("|a,b,c", "f,;,"), "a|,b,c");
        assert_eq!(run("|a,b,c", "tc"), "a,b|,c");
        assert_eq!(run("a,b,|c", "Fa"), "|a,b,c");
        // Not on the line: nothing moves, and a waiting operator is dropped.
        assert_eq!(run("|abc\nx", "dfx"), "|abc\nx");
    }

    #[test]
    fn delete_with_a_motion() {
        assert_eq!(run("|one two three", "dw"), "|two three");
        assert_eq!(run("|one two three", "d2w"), "|three");
        assert_eq!(run("|one two three", "2dw"), "|three");
        // A line's last word goes without its line break.
        assert_eq!(run("one |two\nthree", "dw"), "one| \nthree");
        assert_eq!(run("one |two three", "d$"), "one| ");
        assert_eq!(run("one t|wo", "db"), "one |wo");
        assert_eq!(run("|a,b", "df,"), "|b");
        assert_eq!(run("|a\nb\nc", "dj"), "|c");
        assert_eq!(run("a\n|b\nc", "dG"), "|a");
        assert_eq!(run("a\nb\n|c", "dgg"), "|");
    }

    #[test]
    fn delete_lines() {
        assert_eq!(run("a\n|b\nc", "dd"), "a\n|c");
        assert_eq!(run("a\nb\n|c", "dd"), "a\n|b");
        assert_eq!(run("|a\nb\nc", "2dd"), "|c");
        assert_eq!(run("onl|y", "dd"), "|");
        assert_eq!(run("a\n|b\n", "dd"), "|a\n");
    }

    #[test]
    fn x_and_capital_d_stay_on_the_line() {
        assert_eq!(run("ab|c", "x"), "a|b");
        assert_eq!(run("|abc\nd", "5x"), "|\nd");
        assert_eq!(run("one |two", "D"), "one| ");
    }

    #[test]
    fn change_enters_insert_mode() {
        // `cw` leaves the blank after the word.
        assert_eq!(run("|one two", "cwx<esc>"), "|x two");
        assert_eq!(run("a\n  |b\nc", "ccx<esc>"), "a\n  |x\nc");
        assert_eq!(run("one |two three", "Cx<esc>"), "one |x");
    }

    #[test]
    fn insert_commands_place_the_caret() {
        assert_eq!(run("|ab", "ix<esc>"), "|xab");
        assert_eq!(run("|ab", "ax<esc>"), "a|xb");
        assert_eq!(run("|ab", "Ax<esc>"), "ab|x");
        assert_eq!(run("  a|b", "Ix<esc>"), "  |xab");
        assert_eq!(run("  fo|o\nbar", "ox<esc>"), "  foo\n  |x\nbar");
        assert_eq!(run("  fo|o", "Ox<esc>"), "  |x\n  foo");
    }

    #[test]
    fn yank_and_paste() {
        assert_eq!(run("|a\nb", "yyp"), "a\n|a\nb");
        assert_eq!(run("|a\nb", "yyP"), "|a\na\nb");
        assert_eq!(run("a\n|b", "yyp"), "a\nb\n|b");
        assert_eq!(run("|a\nb", "yy2p"), "a\n|a\na\nb");
        assert_eq!(run("|one two", "ywP"), "one| one two");
        assert_eq!(run("|one two", "ywwp"), "one tone| wo");
        let pane = Pane::new("|one two").keys("yw");
        assert_eq!(pane.clipboard.as_deref(), Some("one "));
    }

    #[test]
    fn paste_takes_what_another_app_copied() {
        let mut pane = Pane::new("|ab").keys("yy");
        pane.clipboard = Some("zz".into());
        assert_eq!(pane.keys("p").shown(), "az|zb");
    }

    #[test]
    fn visual_selects_through_the_cursor_character() {
        assert_eq!(run("|one two", "vl"), "[on]e two");
        assert_eq!(run("one |two", "vb"), "[one t]wo");
        assert_eq!(run("a\n|b\nc", "V"), "a\n[b\n]c");
        assert_eq!(run("|one two", "ve<esc>"), "on|e two");
        assert_eq!(run("|one two", "vex"), "| two");
        assert_eq!(run("|one two", "vecx<esc>"), "|x two");
        assert_eq!(run("a\n|b\nc", "Vd"), "a\n|c");
        assert_eq!(run("|a\nb\nc", "Vjd"), "|c");
        let pane = Pane::new("|one two").keys("vey");
        assert_eq!((pane.shown().as_str(), pane.clipboard.as_deref()), ("|one two", Some("one")));
    }

    #[test]
    fn indent_and_outdent() {
        assert_eq!(run("|a\n\nb\nc", "Vjj>"), "    |a\n\n    b\nc");
        assert_eq!(run("    |a\n  b", "Vj<"), "|a\nb");
        assert_eq!(run("|a", "V<tab>"), "    |a");
        assert_eq!(run("    |a", "V<bs>"), "|a");
        assert_eq!(run("|a\nb", "2>>"), "    |a\n    b");
    }

    #[test]
    fn jk_leaves_insert_mode_and_a_lone_j_is_typed() {
        assert_eq!(run("ab|c", "ixjk"), "ab|xc");
        assert_eq!(run("ab|c", "ijx<esc>"), "abj|xc");
        assert_eq!(run("ab|c", "ijjk"), "ab|jc");
        // No key followed the `j` in time.
        let mut pane = Pane::new("ab|c").keys("ij");
        assert_eq!(pane.shown(), "ab|c");
        let outcome = {
            let view = View { text: &pane.text, selection: pane.selection.clone(), reversed: false };
            pane.vim.flush(&view)
        };
        pane.apply(outcome);
        assert_eq!(pane.shown(), "abj|c");
        assert_eq!(pane.keys("k").shown(), "abjk|c");
    }

    #[test]
    fn leader_runs_commands_and_yanks_the_file() {
        let pane = Pane::new("a|b").keys(" ff s yr");
        assert_eq!(pane.commands, [Command::FileFinder, Command::Save, Command::CopyRelativePath]);
        let pane = Pane::new("a|b").keys(" yg");
        assert_eq!(pane.clipboard.as_deref(), Some("ab\n"));
        assert_eq!(pane.keys("p").shown(), "ab\n|ab");
        assert_eq!(run("a\n|b\nc\n", " va"), "[a\nb\nc\n]");
        // Not a sequence: nothing runs, and the keys aren't typed.
        let pane = Pane::new("a|b").keys(" zq");
        assert_eq!((pane.shown().as_str(), pane.commands.len()), ("a|b", 0));
    }

    #[test]
    fn a_pointer_selection_is_a_visual_one() {
        let mut pane = Pane::new("|one two");
        pane.selection = 0..3;
        assert_eq!(pane.keys("d").shown(), "| two");
    }

    #[test]
    fn undo_and_redo_take_a_count() {
        let pane = Pane::new("|a").keys("u3<c-r>");
        assert_eq!(pane.history, [History::Undo(1), History::Redo(3)]);
    }

    #[test]
    fn keystrokes_become_keys() {
        let key = |source: &'static str| Key::of(&Keystroke::parse(source).expect("a keystroke"));
        assert_eq!(key("shift-g"), Key::Char('G'));
        assert_eq!(key("$"), Key::Char('$'));
        assert_eq!(key("space"), Key::Char(' '));
        assert_eq!(key("escape"), Key::Escape);
        assert_eq!(key("ctrl-["), Key::Escape);
        assert_eq!(key("ctrl-r"), Key::Ctrl('r'));
        assert_eq!(key("cmd-s"), Key::Other);
        assert_eq!(key("left"), Key::Other);
    }
}
