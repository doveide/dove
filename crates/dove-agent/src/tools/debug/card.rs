//! The `debug` tool's card: where the session the agent drives is (starting,
//! running, paused at a stop, ended), the source and stack of a stop, its
//! locals, and what the agent did in it (breakpoints hit, steps,
//! evaluations).

use std::{
    path::Path,
    time::Instant,
};

use dove_agent_model::{DebugCard, DebugState, Frame, Local, Place, SourceLine};
use dove_dap::{Session, protocol::StackFrame};

use super::{Target, block, format, is_closed_scope};
use crate::tools::util;

/// Frames and locals a card shows.
const CARD_FRAMES: usize = 4;
const CARD_LOCALS: usize = 6;
/// Lines of source above the stopped one.
const CARD_CONTEXT: u32 = 2;
/// The longest stop reason shown.
const REASON_CHARS: usize = 120;

/// One debug session's counts, and the card its latest op drew.
#[derive(Default)]
pub(super) struct Tracker {
    program: String,
    started: Option<Instant>,
    /// Stops up to this count are counted.
    counted: u64,
    hits: u32,
    steps: u32,
    evaluations: u32,
    /// The card the running op ends with.
    pub last: Option<DebugCard>,
}

impl Tracker {
    /// A new session of `target`, its stops counted after `stops`.
    pub fn start(&mut self, target: &Target, stops: u64) {
        *self = Self { program: program_name(target), started: Some(Instant::now()), counted: stops, ..Self::default() };
    }

    pub fn stepped(&mut self) {
        self.steps += 1;
    }

    pub fn evaluated(&mut self) {
        self.evaluations += 1;
    }

    /// Count stop number `stops` once, a breakpoint's as a hit.
    pub fn stopped(&mut self, stops: u64, reason: &str) {
        if stops > self.counted {
            self.counted = stops;
            if reason == "breakpoint" || reason == "function breakpoint" || reason == "data breakpoint" {
                self.hits += 1;
            }
        }
    }

    /// A card in `state`, saying `reason`.
    pub fn card(&self, state: DebugState, reason: &str) -> DebugCard {
        let line = format::one_line(reason);
        let (reason, cut) = util::truncate_chars(line.trim(), REASON_CHARS);
        DebugCard {
            program: self.program.clone(),
            state,
            reason: if cut { format!("{reason}…") } else { reason.into_owned() },
            exception: false,
            location: None,
            after: self.started.map(|started| started.elapsed().as_secs_f64()),
            source: Vec::new(),
            stack: Vec::new(),
            locals: Vec::new(),
            breakpoint_hits: self.hits,
            steps: self.steps,
            evaluations: self.evaluations,
        }
    }
}

/// What a card calls the program: its file name, the attached process, or
/// the configuration.
fn program_name(target: &Target) -> String {
    match target {
        Target::Program { program, .. } => program
            .file_name()
            .map_or_else(|| program.display().to_string(), |name| name.to_string_lossy().into_owned()),
        Target::Attach(pid) => format!("pid {pid}"),
        Target::Config(name) => name.clone(),
        Target::Default => "the Run target".to_owned(),
    }
}

/// The card of a stop: why, where, the source there, the top frames and
/// the focused frame's locals.
pub(super) fn stop_card(
    tracker: &Tracker,
    session: &Session,
    reason: &str,
    why: &str,
    frames: &[StackFrame],
    focus: usize,
    cwd: &Path,
) -> DebugCard {
    let label = if why.is_empty() { capitalized(reason) } else { stop_text(why) };
    let mut card = tracker.card(DebugState::Paused, &label);
    card.exception = reason == "exception";
    // The program's own frames: the runtime's (no source here) only when
    // none has source.
    let sourced = frames.iter().any(|frame| place_of(frame).is_some());
    card.stack = frames
        .iter()
        .filter(|frame| !sourced || place_of(frame).is_some())
        .take(CARD_FRAMES)
        .map(|frame| Frame { name: frame.name.clone(), place: format::frame_place(frame, cwd), location: place_of(frame) })
        .collect();
    if let Some(frame) = frames.get(focus) {
        card.location = place_of(frame);
        if let Some(text) = super::source_text(session, frame) {
            card.source = source_lines(&text, frame.line, CARD_CONTEXT);
        }
        card.locals = locals(session, frame);
    }
    card
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// A stop's description as a card says it: lldb's `Exception 0xc0000005
/// encountered at address 0x7ff6…: Access violation reading location
/// 0x0000000000000000` reads `Access violation reading 0x0`.
fn stop_text(why: &str) -> String {
    let text = match why.split_once(": ") {
        Some((head, rest)) if head.starts_with("Exception 0x") && head.contains(" encountered at address ") => rest,
        _ => why,
    };
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut shown = Vec::with_capacity(words.len());
    for (ix, word) in words.iter().enumerate() {
        if *word == "location" && words.get(ix + 1).is_some_and(|next| next.starts_with("0x")) {
            continue;
        }
        shown.push(short_address(word).unwrap_or_else(|| (*word).to_owned()));
    }
    shown.join(" ")
}

/// `0x00000004` as `0x4`; `None` for anything but a hex number.
fn short_address(word: &str) -> Option<String> {
    let digits = word.strip_prefix("0x")?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let trimmed = digits.trim_start_matches('0');
    Some(format!("0x{}", if trimmed.is_empty() { "0" } else { trimmed }))
}

/// `frame`'s source file and line, when it has one on this computer.
fn place_of(frame: &StackFrame) -> Option<Place> {
    let path = frame.source.as_ref()?.file(Path::is_file)?;
    Some(Place { path: path.to_path_buf(), line: frame.line, col: 0 })
}

/// `context` lines above 1-based `line` and `line` itself.
pub(super) fn source_lines(text: &str, line: u32, context: u32) -> Vec<SourceLine> {
    if line == 0 {
        return Vec::new();
    }
    let first = line.saturating_sub(context).max(1);
    text.lines()
        .enumerate()
        .map(|(ix, text)| (ix as u32 + 1, text))
        .skip_while(|(number, _)| *number < first)
        .take_while(|(number, _)| *number <= line)
        .map(|(number, text)| SourceLine {
            number,
            text: util::truncate_chars(text.trim_end(), 200).0.into_owned(),
            current: number == line,
        })
        .collect()
}

/// The focused frame's locals: the first open scope's variables.
fn locals(session: &Session, frame: &StackFrame) -> Vec<Local> {
    let Ok(scopes) = block(session.scopes(frame.id)) else { return Vec::new() };
    let Some(scope) = scopes.iter().find(|scope| !is_closed_scope(scope)) else { return Vec::new() };
    let Ok(variables) = block(session.variables(scope.variables_reference)) else { return Vec::new() };
    variables
        .iter()
        .take(CARD_LOCALS)
        .map(|variable| {
            let value = format::one_line(&variable.value);
            let null = is_null(&value);
            // A null pointer reads `0x0`, not sixteen zeros.
            let value = if null && value.trim().starts_with("0x") { "0x0".to_owned() } else { value };
            Local { null, name: variable.name.clone(), value }
        })
        .collect()
}

/// A null pointer, `None`, `nil` or `null`.
pub(super) fn is_null(value: &str) -> bool {
    let value = value.trim();
    let hex_zero = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c == '0'));
    hex_zero || matches!(value, "nullptr" | "NULL" | "None" | "nil" | "null" | "<nil>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_lines_end_at_the_stopped_line() {
        let text = "a\nb\nc\nd\ne\n";
        let lines = source_lines(text, 4, 2);
        let shown: Vec<(u32, &str, bool)> = lines.iter().map(|line| (line.number, line.text.as_str(), line.current)).collect();
        assert_eq!(shown, vec![(2, "b", false), (3, "c", false), (4, "d", true)]);
        assert_eq!(source_lines(text, 1, 2).len(), 1);
        assert!(source_lines(text, 0, 2).is_empty());
    }

    #[test]
    fn null_values_are_flagged() {
        for null in ["0x0", "0x0000000000000000", "nullptr", "None", "nil"] {
            assert!(is_null(null), "{null}");
        }
        for value in ["0x10", "42", "\"0x0\"", "0x"] {
            assert!(!is_null(value), "{value}");
        }
    }

    #[test]
    fn an_access_violation_reads_short() {
        assert_eq!(
            stop_text("Exception 0xc0000005 encountered at address 0x7ff633cb14c5: Access violation reading location 0x0000000000000000"),
            "Access violation reading 0x0"
        );
        assert_eq!(stop_text("Access violation writing location 0x00000004"), "Access violation writing 0x4");
        assert_eq!(stop_text("Breakpoint 1.1"), "Breakpoint 1.1");
    }

    #[test]
    fn the_tracker_counts_each_stop_once() {
        let mut tracker = Tracker::default();
        tracker.start(&Target::Program { program: "C:/x/kestrel.exe".into(), args: Vec::new(), cwd: ".".into(), stop_on_entry: false }, 3);
        tracker.stopped(3, "breakpoint");
        tracker.stopped(4, "breakpoint");
        tracker.stopped(4, "breakpoint");
        tracker.stepped();
        tracker.stepped();
        tracker.evaluated();
        let card = tracker.card(DebugState::Paused, "breakpoint\nhit");
        assert_eq!((card.program.as_str(), card.reason.as_str()), ("kestrel.exe", "breakpoint hit"));
        assert_eq!((card.breakpoint_hits, card.steps, card.evaluations), (1, 2, 1));
    }
}
