//! Reading a program's output as a log: each line's time, level, target
//! ("dove-git::gutter"), message and the source place it names
//! ("gutter.rs:61"), whatever logger wrote it (env_logger, tracing, or the
//! plain `14:02:07.118 INFO target message` the design shows). A line that
//! is not a log record keeps its words, with the time it arrived.
//!
//! Also what a crash says: Rust's `thread 'main' panicked at path:line:col:`
//! and the message under it.

use std::path::{Path, PathBuf};

use gpui_kit::SharedString;

/// How much a line says it matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Trace => "TRACE",
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        let word = word.trim_matches(|c: char| matches!(c, '[' | ']' | ':' | '(' | ')'));
        Some(match word.to_ascii_uppercase().as_str() {
            "TRACE" | "TRC" => Level::Trace,
            "DEBUG" | "DBG" => Level::Debug,
            "INFO" | "INF" => Level::Info,
            "WARN" | "WARNING" | "WRN" => Level::Warn,
            "ERROR" | "ERR" | "FATAL" | "CRITICAL" => Level::Error,
            _ => return None,
        })
    }
}

/// A source place a line names: the file as written and its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub path: PathBuf,
    pub line: u32,
}

impl Place {
    /// "gutter.rs:61": the file's name and line, as the log shows it. The
    /// name follows the last `/` or `\` on every OS: a program's output can
    /// name another system's paths (a cross build, a Windows tool under
    /// Wine or WSL).
    pub fn label(&self) -> String {
        let path = self.path.to_string_lossy();
        let name = path.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or(&path);
        format!("{name}:{}", self.line)
    }
}

/// One line of output, read.
#[derive(Clone, Debug, PartialEq)]
pub struct LogLine {
    /// "14:02:07.118": the time the line gives, else when it arrived.
    pub time: SharedString,
    pub level: Option<Level>,
    pub target: Option<SharedString>,
    pub message: SharedString,
    pub place: Option<Place>,
    /// It came on stderr.
    pub stderr: bool,
}

impl LogLine {
    pub fn is_warning(&self) -> bool {
        self.level == Some(Level::Warn)
    }

    /// An error record, or a panic's first line.
    pub fn is_error(&self) -> bool {
        self.level == Some(Level::Error) || panic_place(&self.message).is_some()
    }

    /// Whether `filter` (lowercase) is in its words.
    pub fn matches(&self, filter: &str) -> bool {
        filter.is_empty()
            || self.message.to_lowercase().contains(filter)
            || self.target.as_ref().is_some_and(|target| target.to_lowercase().contains(filter))
    }
}

/// Read `raw` (escape codes already taken out), which arrived at `arrived`
/// ("14:02:07.118").
pub fn parse(raw: &str, arrived: &str, stderr: bool) -> LogLine {
    let text = raw.trim_end();
    let mut rest = text.trim_start();
    let mut time = None;
    // env_logger's `[2024-01-01T12:00:00Z INFO  target] message`.
    let bracketed = rest.starts_with('[') && rest.find(']').is_some_and(|end| {
        let inside = &rest[1..end];
        inside.split_whitespace().any(|word| Level::parse(word).is_some())
    });
    let mut level = None;
    let mut target = None;
    if bracketed {
        let end = rest.find(']').unwrap_or(0);
        let mut words = rest[1..end].split_whitespace().peekable();
        // `2024-01-01 14:02:07`: the date is skipped, the clock read.
        if words.peek().is_some_and(|first| is_date(first)) {
            words.next();
        }
        if let Some(first) = words.peek().copied()
            && let Some(clock) = clock_of(first)
        {
            time = Some(clock);
            words.next();
        }
        if let Some(word) = words.next() {
            level = Level::parse(word);
        }
        target = words.next().map(|word| SharedString::from(word.to_owned()));
        rest = rest[end + 1..].trim_start();
    } else {
        // A leading time or date-time, or a date then a time.
        if let Some(first) = rest.split_whitespace().next()
            && let Some(clock) = clock_of(first)
        {
            time = Some(clock);
            rest = rest[first.len()..].trim_start();
        } else if let Some(date) = rest.split_whitespace().next().filter(|first| is_date(first))
            && let Some(second) = rest[date.len()..].split_whitespace().next()
            && let Some(clock) = clock_of(second)
        {
            time = Some(clock);
            rest = rest[date.len()..].trim_start();
            rest = rest[second.len()..].trim_start();
        }
        if let Some(first) = rest.split_whitespace().next()
            && let Some(found) = Level::parse(first)
            && first.chars().any(|c| c.is_ascii_uppercase())
        {
            level = Some(found);
            rest = rest[first.len()..].trim_start();
            // A target: a word of a module path, `dove_git::gutter:` (tracing)
            // or `dove-git` (the design's). "Error: config not found" is a
            // sentence: no target after a level with a colon.
            if !first.ends_with(':')
                && let Some(word) = rest.split_whitespace().next()
                && is_target(word)
                && rest.len() > word.len()
            {
                target = Some(SharedString::from(word.trim_end_matches(':').to_owned()));
                rest = rest[word.len()..].trim_start();
            }
        }
    }
    // A panic's header keeps its words, as Rust prints them (the crash card
    // links its place).
    let (message, place) = if panic_place(text).is_some() { (rest.to_owned(), None) } else { take_place(rest) };
    LogLine {
        time: time.unwrap_or_else(|| SharedString::from(arrived.to_owned())),
        level,
        target,
        message: SharedString::from(message),
        place,
        stderr,
    }
}

/// A date word, `2024-01-01`.
fn is_date(word: &str) -> bool {
    let bytes = word.as_bytes();
    bytes.len() == 10 && bytes.iter().enumerate().all(|(ix, byte)| if ix == 4 || ix == 7 { *byte == b'-' } else { byte.is_ascii_digit() })
}

/// "14:02:07.118" from a leading time word: `14:02:07.118`,
/// `2024-01-01T14:02:07.118123Z`, `2024-01-01 14:02:07`.
fn clock_of(word: &str) -> Option<SharedString> {
    let clock = match word.find('T') {
        Some(t) if word[..t].contains('-') => &word[t + 1..],
        _ => word,
    };
    let clock = clock.trim_end_matches('Z');
    let clock = clock.split(['+']).next()?;
    let mut parts = clock.splitn(3, ':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |part: &str, len: usize| part.len() == len && part.bytes().all(|b| b.is_ascii_digit());
    let (secs, fraction) = match s.split_once('.') {
        Some((secs, fraction)) => (secs, Some(fraction)),
        None => (s, None),
    };
    if !(digits(h, 2) && digits(m, 2) && digits(secs, 2)) {
        return None;
    }
    let millis = fraction
        .filter(|fraction| !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit()))
        .map(|fraction| format!(".{:0<3}", &fraction[..fraction.len().min(3)]))
        .unwrap_or_else(|| ".000".to_owned());
    Some(format!("{h}:{m}:{secs}{millis}").into())
}

/// Whether `word` reads as a logger's target: a module path or a crate
/// name, with no spaces and none of a sentence's punctuation.
fn is_target(word: &str) -> bool {
    let word = word.trim_end_matches(':');
    !word.is_empty()
        && word.len() <= 64
        && word.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':'))
        && (word.contains("::") || word.contains('-') || word.contains('_') || word.len() <= 12)
}

/// The message without the source place at its end (or after "at"), and
/// that place.
fn take_place(message: &str) -> (String, Option<Place>) {
    let words: Vec<&str> = message.split_whitespace().collect();
    let Some(last) = words.last() else {
        return (message.to_owned(), None);
    };
    let Some(place) = place_of(last) else {
        return (message.to_owned(), None);
    };
    let mut cut = message.trim_end();
    cut = cut[..cut.len() - last.len()].trim_end();
    if let Some(stripped) = cut.strip_suffix(" at").or_else(|| cut.strip_suffix(" in")) {
        cut = stripped.trim_end();
    }
    if cut.is_empty() {
        return (message.to_owned(), Some(place));
    }
    (cut.to_owned(), Some(place))
}

/// `src/gutter.rs:61`, `gutter.rs:61:5` or `(gutter.rs:61)` as a place.
pub fn place_of(word: &str) -> Option<Place> {
    let word = word.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '[' | ']' | '`' | '\''));
    let word = word.trim_end_matches([':', '.']);
    let mut parts = word.rsplitn(3, ':');
    let last = parts.next()?;
    let (path, line) = match (parts.next(), parts.next()) {
        // path:line:col
        (Some(line), Some(path)) if line.bytes().all(|b| b.is_ascii_digit()) && last.bytes().all(|b| b.is_ascii_digit()) => {
            (path, line)
        }
        // path:line
        (Some(path), rest) => {
            let path = match rest {
                Some(drive) => &word[..drive.len() + 1 + path.len()],
                None => path,
            };
            (path, last)
        }
        _ => return None,
    };
    let line: u32 = line.parse().ok().filter(|line| *line > 0)?;
    let extension = Path::new(path).extension()?.to_str()?;
    if !SOURCE_EXTENSIONS.contains(&extension) {
        return None;
    }
    Some(Place {
        path: PathBuf::from(path),
        line,
    })
}

const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "go", "py", "js", "mjs", "cjs", "ts", "tsx", "jsx", "c", "cc", "cpp", "cxx", "h", "hpp", "cs", "java", "kt",
    "swift", "rb", "php", "zig", "lua",
];

/// `library/std/src/panicking.rs` of `/rustc/<commit>/library/std/src/panicking.rs`:
/// a place in Rust's own library, as backtraces name it (Windows ones with
/// `\` after the commit), relative to the toolchain's Rust sources.
pub fn rust_library_part(path: &Path) -> Option<PathBuf> {
    let text = path.to_string_lossy().replace('\\', "/");
    let (_commit, rest) = text.strip_prefix("/rustc/")?.split_once('/')?;
    rest.starts_with("library/").then(|| rest.split('/').collect())
}

/// Where a Rust panic happened, from its first line: `thread 'main'
/// panicked at crates/dove-git/src/gutter.rs:88:5:` (or the older
/// `panicked at 'message', src/main.rs:4:5`), and the thread.
pub fn panic_place(line: &str) -> Option<(SharedString, Place)> {
    let rest = line.trim().strip_prefix("thread '")?;
    let (thread, rest) = rest.split_once('\'')?;
    // Newer Rust names the thread's id too: `thread 'main' (22768) panicked`.
    let rest = rest.trim_start();
    let rest = match rest.strip_prefix('(').and_then(|id| id.split_once(')')) {
        Some((id, after)) if id.chars().all(|ch| ch.is_ascii_digit()) => after.trim_start(),
        _ => rest,
    };
    let rest = rest.strip_prefix("panicked at ")?;
    let place = rest.split_whitespace().rev().find_map(place_of)?;
    Some((SharedString::from(thread.to_owned()), place))
}

/// A crash as the output tells it: where the panic happened, on which
/// thread, and its message (the line after the panic's first).
#[derive(Clone, Debug, PartialEq)]
pub struct Panic {
    pub thread: SharedString,
    pub place: Place,
    pub message: SharedString,
}

/// The last panic in `lines` (oldest first), with its message.
pub fn last_panic<'a>(lines: impl DoubleEndedIterator<Item = &'a str> + Clone) -> Option<Panic> {
    let all: Vec<&str> = lines.collect();
    let ix = all.iter().rposition(|line| panic_place(line).is_some())?;
    let (thread, place) = panic_place(all[ix])?;
    // The old form keeps the message on the same line, in quotes.
    let inline = all[ix]
        .split_once("panicked at '")
        .and_then(|(_, rest)| rest.rsplit_once("', "))
        .map(|(message, _)| message.to_owned());
    let message = inline
        .or_else(|| all.get(ix + 1).map(|line| line.trim().to_owned()))
        .filter(|message| !message.is_empty() && !message.starts_with("note:"))
        .unwrap_or_default();
    Some(Panic {
        thread,
        place,
        message: message.into(),
    })
}

/// Lines a [`DebugLog`] keeps.
const DEBUG_LOG_LINES: usize = 20_000;

/// The debugged program's output read as a log: the debug console's stdout
/// and stderr lines, which the Output tab shows while debugging as it shows
/// a run's (frame "Run tab · empty, loading and error states", Inspector
/// while running).
#[derive(Default)]
pub struct DebugLog {
    lines: std::collections::VecDeque<LogLine>,
    /// Console lines read so far, by the console's count of lines pushed.
    read: u64,
    warnings: usize,
    errors: usize,
}

impl DebugLog {
    pub fn lines(&self) -> &std::collections::VecDeque<LogLine> {
        &self.lines
    }

    /// Whether the console got lines since the last read (of `pushed`).
    pub fn behind(&self, pushed: u64) -> bool {
        pushed > self.read
    }

    pub fn warnings(&self) -> usize {
        self.warnings
    }

    pub fn errors(&self) -> usize {
        self.errors
    }

    /// Forget the lines (a new session, or Clear); what was read stays read.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.warnings = 0;
        self.errors = 0;
    }

    /// Read what the console got since the last read. `console` is its
    /// kept lines, oldest first, the last of the `pushed` it ever got: each
    /// with `Some(stderr)` when it is the program's output, else `None`.
    /// Lines with no time take `arrived`. Whether any line was added.
    pub fn read<'a>(&mut self, pushed: u64, console: impl ExactSizeIterator<Item = (Option<bool>, &'a str)>, arrived: &str) -> bool {
        let first = pushed.saturating_sub(console.len() as u64);
        let skip = self.read.saturating_sub(first) as usize;
        let mut added = false;
        for (stderr, text) in console.skip(skip) {
            let Some(stderr) = stderr else { continue };
            let line = parse(&dove_build::ansi::strip(text), arrived, stderr);
            if line.is_warning() {
                self.warnings += 1;
            } else if line.is_error() {
                self.errors += 1;
            }
            if self.lines.len() == DEBUG_LOG_LINES {
                self.lines.pop_front();
            }
            self.lines.push_back(line);
            added = true;
        }
        self.read = pushed;
        added
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_designs_plain_records_split_into_their_parts() {
        let line = parse(
            "14:02:11.904 WARN dove-git::gutter refresh took 182ms (budget 16ms) gutter.rs:61",
            "09:00:00.000",
            false,
        );
        assert_eq!(line.time.as_ref(), "14:02:11.904");
        assert_eq!(line.level, Some(Level::Warn));
        assert_eq!(line.target.as_deref(), Some("dove-git::gutter"));
        assert_eq!(line.message.as_ref(), "refresh took 182ms (budget 16ms)");
        assert_eq!(line.place.as_ref().map(Place::label).as_deref(), Some("gutter.rs:61"));
    }

    #[test]
    fn tracing_and_env_logger_records_read_the_same() {
        let tracing = parse(
            "2024-05-01T14:02:07.118123Z  INFO dove_settings: loaded ~/.config/dove/settings.json",
            "x",
            false,
        );
        assert_eq!(tracing.time.as_ref(), "14:02:07.118");
        assert_eq!(tracing.level, Some(Level::Info));
        assert_eq!(tracing.target.as_deref(), Some("dove_settings"));
        assert_eq!(tracing.message.as_ref(), "loaded ~/.config/dove/settings.json");

        let env = parse("[2024-05-01T14:02:08Z ERROR dove::lsp] rust-analyzer crashed", "x", true);
        assert_eq!(env.time.as_ref(), "14:02:08.000");
        assert_eq!(env.level, Some(Level::Error));
        assert_eq!(env.target.as_deref(), Some("dove::lsp"));
        assert_eq!(env.message.as_ref(), "rust-analyzer crashed");
    }

    #[test]
    fn plain_output_keeps_its_words_and_the_time_it_came() {
        let line = parse("Listening on http://localhost:5173", "10:11:12.013", false);
        assert_eq!(line.time.as_ref(), "10:11:12.013");
        assert_eq!(line.level, None);
        assert_eq!(line.target, None);
        assert_eq!(line.message.as_ref(), "Listening on http://localhost:5173");
        assert_eq!(line.place, None);
        // A sentence that merely starts with a level word is not a record.
        let sentence = parse("Error: config not found", "x", true);
        assert_eq!(sentence.level, Some(Level::Error));
        assert_eq!(sentence.message.as_ref(), "config not found");
        let lower = parse("info about the build", "x", false);
        assert_eq!(lower.level, None);
        // A panic's header reads as Rust printed it, place and all.
        let panic = parse("thread 'main' panicked at crates/dove-git/src/gutter.rs:88:5:", "x", true);
        assert_eq!(panic.message.as_ref(), "thread 'main' panicked at crates/dove-git/src/gutter.rs:88:5:");
        assert_eq!(panic.place, None);
    }

    #[test]
    fn places_need_a_source_file_and_a_line() {
        assert_eq!(place_of("src/gutter.rs:61:5").map(|p| (p.path, p.line)), Some(("src/gutter.rs".into(), 61)));
        assert_eq!(place_of("(tree.rs:233)").map(|p| p.line), Some(233));
        assert_eq!(place_of(r"C:\code\dove\src\main.rs:14").map(|p| p.label()), Some("main.rs:14".to_owned()));
        assert_eq!(place_of("localhost:5173"), None);
        assert_eq!(place_of("12:30"), None);
        assert_eq!(place_of("gutter.rs:0"), None);
    }

    #[test]
    fn a_panic_gives_its_place_thread_and_message() {
        let output = [
            "14:06:32.002 INFO dove-git::gutter refreshed 0 hunks",
            "thread 'main' panicked at crates/dove-git/src/gutter.rs:88:5:",
            "attempt to subtract with overflow",
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
        ];
        let panic = last_panic(output.iter().copied()).expect("a panic");
        assert_eq!(panic.thread.as_ref(), "main");
        assert_eq!(panic.place.label(), "gutter.rs:88");
        assert_eq!(panic.message.as_ref(), "attempt to subtract with overflow");

        let old = ["thread 'worker' panicked at 'index out of bounds', src/main.rs:4:5"];
        let panic = last_panic(old.iter().copied()).expect("an old-style panic");
        assert_eq!(panic.thread.as_ref(), "worker");
        assert_eq!(panic.message.as_ref(), "index out of bounds");
        assert_eq!(panic.place.line, 4);

        // Newer Rust: the thread's id, and Windows paths.
        let windows = ["thread 'main' (22768) panicked at crates\\dove-git\\src\\gutter.rs:69:9:", "attempt to subtract with overflow"];
        let panic = last_panic(windows.iter().copied()).expect("a panic with a thread id");
        assert_eq!(panic.thread.as_ref(), "main");
        assert_eq!(panic.place.label(), "gutter.rs:69");
        assert_eq!(panic.message.as_ref(), "attempt to subtract with overflow");

        assert!(last_panic(["all fine"].iter().copied()).is_none());
    }

    #[test]
    fn a_debug_log_reads_each_program_line_once() {
        let mut log = DebugLog::default();
        let warn = "14:02:11.904 WARN dove-git::gutter refresh took 182ms (budget 16ms) gutter.rs:61";
        let console = [(Some(false), "14:02:07.118 INFO dove starting"), (None, "debounce.as_millis()"), (Some(true), warn)];
        assert!(log.read(3, console.iter().copied(), "x"));
        // The console dropped its oldest line and got one more.
        let later = [(None, "debounce.as_millis()"), (Some(true), warn), (Some(false), "14:02:12.240 INFO dove-terminal shell started")];
        assert!(log.read(4, later.iter().copied(), "x"));
        assert!(!log.read(4, later.iter().copied(), "x"));
        let messages: Vec<&str> = log.lines().iter().map(|line| line.message.as_ref()).collect();
        assert_eq!(messages, ["starting", "refresh took 182ms (budget 16ms)", "shell started"]);
        assert_eq!((log.warnings(), log.errors()), (1, 0));

        log.clear();
        assert!(log.lines().is_empty());
        assert!(!log.read(4, later.iter().copied(), "x"), "lines read before Clear stay read");
    }

    #[test]
    fn a_backtrace_place_in_std_is_a_part_of_rusts_own_library() {
        let part = |path: &str| rust_library_part(Path::new(path));
        assert_eq!(part("/rustc/90b35a6239c3d8bdabc530a6a0816f7ff89a0aaf/library/std/src/panicking.rs"), Some(PathBuf::from("library/std/src/panicking.rs")));
        assert_eq!(part(r"/rustc/90b35a6239c/library\core\src\panicking.rs"), Some(PathBuf::from("library/core/src/panicking.rs")));
        assert_eq!(part("src/main.rs"), None);
        assert_eq!(part("/home/me/rustc/abc/library/x.rs"), None);
        assert_eq!(part("/rustc/abc/src/tools/x.rs"), None);
    }

    #[test]
    fn a_date_then_a_time_reads_the_time_and_the_level() {
        let line = parse("2024-01-01 14:02:07 ERROR db down", "09:00:00.000", false);
        assert_eq!(line.time.as_ref(), "14:02:07.000");
        assert_eq!(line.level, Some(Level::Error));
        assert!(!line.message.contains("2024"), "{}", line.message);
    }
}
