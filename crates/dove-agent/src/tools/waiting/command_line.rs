//! The command line's way of waiting for a person: a question, and a
//! program reading the answer. And the fallback for every surface: a
//! program that does nothing at all.
//!
//! [`decide`] is the whole decision, over facts alone; [`CommandLine`]
//! gathers them.

use std::{sync::LazyLock, time::Duration};

use regex::Regex;

use super::{Detector, Limits, Seen, WaitReason};

/// Whether a process `seen` is blocked reading its input: the pipe dove
/// holds to it ([`dove_os::process::Stdin::read_waits`]), or a terminal it
/// was stopped for (a process that reads the terminal from the background
/// is stopped by `SIGTTIN`).
fn reading(seen: &Seen<'_>) -> bool {
    seen.stopped || seen.stdin.is_some_and(|stdin| stdin.read_waits(seen.pids))
}

/// A line longer than this is no question.
const MAX_QUESTION: usize = 300;

/// A choice to make (`[y/N]`, `(yes/no)`, `[y]/n`), a key to press
/// (`Press any key to continue`, `Press ENTER`), a secret to type
/// (`Password:`, `Enter passphrase for key '…':`).
static ASKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
          (?:^|[^a-z0-9]) (?P<choice> [\[(]? y(?:es)? [\])]? \s*/\s* [\[(]? no? [\])]? ) (?:[^a-z0-9]|$)
        | \b(?:press|hit|strike) \s+ (?:the\s+)? (?:any\s+key | [<\[]? (?:enter|return)\b )
        | \b(?:password|passphrase|passcode)\b .{0,120} : \s* $",
    )
    .expect("question pattern")
});

/// What may follow a choice on a line that still asks it: blanks,
/// punctuation and defaults in brackets (`(yes/no/[fingerprint])? `,
/// `[y/N] (default: N) `), no words. Words after the choice were printed
/// after the answer: a pipe echoes no line end, so the program goes on on
/// the question's line (`Continue? [y/N] Deploying...`).
static AFTER_CHOICE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[^\p{L}\p{N}\[(]|\[[^\[\]]*\]|\([^()]*\))*$").expect("after a choice pattern"));

/// A line that ends the way a prompt does: `?` or `:` (and a default in
/// brackets after it), or a `>` that is no arrow.
static MAY_ASK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?x) (?: [?:] \s* (?: [\[(] [^\[\]()]{0,40} [\])] )? | (?:^|[^-=]) > ) \s* $").expect("prompt pattern"));

/// A line that ends in a question mark (and a default in brackets after
/// it).
static MARKED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?x) \? \s* (?: [\[(] [^\[\]()]{0,40} [\])] )? \s* $").expect("question mark pattern"));

/// The last line of a program's output, read as a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Question<'a> {
    pub text: &'a str,
    /// It asks in so many words ([`ASKS`], a choice with no words after
    /// it); otherwise it only ends like a prompt.
    pub sure: bool,
    /// It ends in a question mark.
    pub marked: bool,
    /// The program left the line unfinished, as one does before reading
    /// the answer.
    pub open: bool,
}

impl Question<'_> {
    /// It reads as a question by its words alone, with nobody seen reading
    /// the answer: it asks in so many words, or was left unfinished on a
    /// question mark. A colon or a `>` left open is how any label or REPL
    /// ends (`Uploading: `, `sqlite> `) and asks nothing by itself.
    fn asks(&self) -> bool {
        self.sure || (self.open && self.marked)
    }
}

/// `tail`, the end of a program's output (colors removed), when its last
/// line reads like a question.
pub(crate) fn question(tail: &str) -> Option<Question<'_>> {
    let open = !tail.ends_with(['\n', '\r']);
    let text = tail.rsplit(['\n', '\r']).map(str::trim).find(|line| !line.is_empty())?;
    if text.chars().count() > MAX_QUESTION {
        return None;
    }
    let sure = asks_in_words(text);
    (sure || MAY_ASK.is_match(text)).then_some(Question { text, sure, marked: MARKED.is_match(text), open })
}

/// Whether `line` asks in so many words: a key to press, a secret to type,
/// or a choice that nothing worded follows ([`AFTER_CHOICE`]).
fn asks_in_words(line: &str) -> bool {
    ASKS.captures_iter(line).any(|found| found.name("choice").is_none_or(|choice| AFTER_CHOICE.is_match(&line[choice.end()..])))
}

/// How far back from the end of its output a program's unanswered
/// question is looked for.
const UNANSWERED_LINES: usize = 8;

/// The question a program asked last and went on without an answer to (it
/// read the end of its input, or ran out of time), from `tail`, the end
/// of its output (colors removed): the last line, when it asks in so many
/// words (the shape of a prompt alone is how any output may end: a page
/// with no line end, `total:`); else a line shortly before with a choice
/// to make, up to the end
/// of the choice (`Continue? [y/N] Traceback (most recent call last):`
/// asked `Continue? [y/N]`, and so did the `input("Continue? [y/N] ")` a
/// traceback quotes).
pub(crate) fn unanswered(tail: &str) -> Option<&str> {
    let last = question(tail).filter(|question| question.sure).map(|question| question.text);
    let earlier = || tail.lines().rev().take(UNANSWERED_LINES).find(|line| choice(line).is_some());
    let line = last.or_else(earlier)?;
    let asked = choice(line).map_or(line, |(start, end)| &line[start..end]).trim();
    (asked.chars().count() <= MAX_QUESTION).then_some(asked)
}

/// Where in `line` the question with a choice to make (`[y/N]`) starts and
/// ends: through the word the choice is part of, and, in source code that
/// asks, from the opening quote of the string it passes.
fn choice(line: &str) -> Option<(usize, usize)> {
    let choice = ASKS.captures(line)?.name("choice")?;
    let (before, after) = (&line[..choice.start()], &line[choice.end()..]);
    let quote = before.rfind(['"', '\'']).filter(|&at| before[..at].trim_end().ends_with('('));
    let end = choice.end() + after.find(char::is_whitespace).unwrap_or(after.len());
    Some((quote.map_or(0, |at| at + 1), end))
}

/// What is known of a quiet program.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Facts<'a> {
    /// Since it last printed.
    pub quiet: Duration,
    /// For how long it has done no work; `None`: not measurable here.
    pub idle: Option<Duration>,
    /// The end of its output.
    pub tail: &'a str,
    /// A process of it is blocked reading its input ([`reading`]).
    /// `false` is "not seen", never "it isn't": some readers can't be
    /// seen.
    pub reading: bool,
}

/// Whether a program of which `facts` are known waits for a person.
///
/// - A question last on screen and a process blocked reading: a prompt,
///   after [`Limits::prompt`] without output or work.
/// - A question and no reader seen: a prompt only when the text asks by
///   itself ([`Question::asks`]) and after [`Limits::guess`] of measured
///   stillness, so that a line ending in a colon before a long computation
///   or download is none.
/// - No output and no work for [`Limits::stalled`]: stalled. "No work" is
///   no CPU time and no new process in the program's own tree: one that
///   waits on another machine, a database or a lock looks the same, so a
///   stall is news for whoever waits, never a verdict.
pub(crate) fn decide(facts: &Facts<'_>, limits: &Limits) -> Option<WaitReason> {
    let still = |limit: Duration, unmeasured: bool| facts.quiet >= limit && facts.idle.map_or(unmeasured, |idle| idle >= limit);
    if let Some(question) = question(facts.tail) {
        let prompt = if facts.reading { still(limits.prompt, true) } else { question.asks() && still(limits.guess, false) };
        if prompt {
            return Some(WaitReason::Prompt { question: question.text.to_owned(), reading: facts.reading });
        }
    }
    still(limits.stalled, false).then_some(WaitReason::Stalled { quiet: facts.quiet, reading: facts.reading })
}

/// The command line's detector: a prompt, else a stall.
pub(crate) struct CommandLine;

impl Detector for CommandLine {
    fn detect(&mut self, seen: &Seen<'_>) -> Option<WaitReason> {
        let facts = |reading| Facts { quiet: seen.quiet, idle: seen.idle, tail: seen.tail, reading };
        let (unread, read) = (decide(&facts(false), seen.limits), decide(&facts(true), seen.limits));
        // Finding a blocked reader walks the tree: only when it changes
        // the answer.
        if unread == read {
            unread
        } else if reading(seen) {
            read
        } else {
            unread
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(tail: &str) -> Option<(&str, bool, bool)> {
        question(tail).map(|question| (question.text, question.sure, question.open))
    }

    #[test]
    fn the_last_line_is_read_as_a_question_or_not() {
        // Asked in so many words, open (no line end yet) or not.
        assert_eq!(asks("Continue? [y/N] "), Some(("Continue? [y/N]", true, true)));
        assert_eq!(asks("building\nDo you want to continue? [Y/n] "), Some(("Do you want to continue? [Y/n]", true, true)));
        assert_eq!(asks("Proceed ([y]/n)? "), Some(("Proceed ([y]/n)?", true, true)));
        assert_eq!(
            asks("Are you sure you want to continue connecting (yes/no/[fingerprint])? "),
            Some(("Are you sure you want to continue connecting (yes/no/[fingerprint])?", true, true))
        );
        assert_eq!(asks("Overwrite (y/n)\r\n"), Some(("Overwrite (y/n)", true, false)));
        assert_eq!(asks("Press any key to continue . . . \r\n"), Some(("Press any key to continue . . .", true, false)));
        assert_eq!(asks("Press ENTER to exit\n"), Some(("Press ENTER to exit", true, false)));
        assert_eq!(asks("Hit [Enter] when done"), Some(("Hit [Enter] when done", true, true)));
        assert_eq!(asks("Password: "), Some(("Password:", true, true)));
        assert_eq!(asks("[sudo] password for kj: "), Some(("[sudo] password for kj:", true, true)));
        assert_eq!(
            asks("Enter passphrase for key 'C:/Users/kj/.ssh/id_ed25519': "),
            Some(("Enter passphrase for key 'C:/Users/kj/.ssh/id_ed25519':", true, true))
        );
        // Only shaped like a prompt.
        assert_eq!(asks("Project name: "), Some(("Project name:", false, true)));
        assert_eq!(asks("Ok to proceed? (y) "), Some(("Ok to proceed? (y)", false, true)));
        assert_eq!(asks("Port [8080]: "), Some(("Port [8080]:", false, true)));
        assert_eq!(asks("Which one?\n"), Some(("Which one?", false, false)));
        assert_eq!(asks(">>> "), Some((">>>", false, true)));
        // Which of them ask by their words alone, nobody seen reading.
        let alone = |tail: &str| question(tail).is_some_and(|question| question.asks());
        for tail in ["Continue? [y/N] ", "Overwrite (y/n)\r\n", "Password: ", "Ok to proceed? (y) ", "Really delete? "] {
            assert!(alone(tail), "{tail:?}");
        }
        for tail in ["Project name: ", "Port [8080]: ", "Uploading: ", "Which one?\n", ">>> ", "sqlite> "] {
            assert!(!alone(tail), "{tail:?}");
        }
        assert_eq!(asks("sqlite> "), Some(("sqlite>", false, true)));
        // Not questions.
        for tail in [
            "",
            "\n",
            "Compiling dove-agent v0.1.0\n",
            "   Compiling dove v0.1.0 (C:/p/dove)",
            "  ➜  press h + enter to show help\n",
            "Press Ctrl+C to quit\n",
            "Listening on http://localhost:5173\n",
            "src/main.rs => target/main.o =>",
            "next ->",
            "proxy/node ready\n",
            "Checking the password store\n",
            "100%",
        ] {
            assert_eq!(asks(tail), None, "{tail:?}");
        }
        // A question, then something else: the something else is the last line.
        assert_eq!(asks("Continue? [y/N] \nno answer\n"), None);
        // Output after the answer, on the question's line (a pipe echoes no
        // line end): the choice is behind it. Defaults after it are not.
        assert_eq!(asks("Continue? [y/N] Deploying..."), None);
        assert_eq!(asks("Continue? [y/N] y\n"), None);
        assert_eq!(asks("Continue? [y/N] (default: N) "), Some(("Continue? [y/N] (default: N)", true, true)));
        // Too long to be one.
        assert_eq!(asks(&format!("{}: ", "x".repeat(MAX_QUESTION))), None);
    }

    #[test]
    fn a_question_nobody_answered_is_found_at_the_end_of_the_output() {
        assert_eq!(unanswered("Removing 3 files\nContinue? [y/N] "), Some("Continue? [y/N]"));
        assert_eq!(unanswered("Press any key to continue . . . \r\n"), Some("Press any key to continue . . ."));
        // The program went on on the same line, and below it.
        assert_eq!(unanswered("Do you want to continue? [Y/n] Abort.\n"), Some("Do you want to continue? [Y/n]"));
        let python = "Continue? [y/N] Traceback (most recent call last):\n  File \"ask.py\", line 1, in <module>\n    \
                      input(\"Continue? [y/N] \")\nEOFError: EOF when reading a line\n";
        assert_eq!(unanswered(python), Some("Continue? [y/N]"), "the nearest line that asks, a line of source here");
        assert_eq!(
            unanswered("Are you sure you want to continue connecting (yes/no/[fingerprint])? Host key verification failed.\n"),
            Some("Are you sure you want to continue connecting (yes/no/[fingerprint])?")
        );
        assert_eq!(unanswered("Password: "), Some("Password:"));
        // A prompt shape alone is the end of any output: a page with no
        // line end, a total, a file that ends in a question, a REPL.
        for tail in ["Summary:\n", "test result: ok. 3 passed\n", "<html>\n</html>", "total:", "Is it done?", "sqlite> ", "Project name: "]
        {
            assert_eq!(unanswered(tail), None, "{tail:?}");
        }
        // Too far back to be what it stopped on.
        let far = format!("Continue? [y/N] yes\n{}", "line\n".repeat(UNANSWERED_LINES));
        assert_eq!(unanswered(&far), None);
    }

    /// The decision table: `(tail, reading, quiet ms, idle ms, what)`.
    #[test]
    fn a_quiet_program_waits_for_someone_only_on_these_facts() {
        const NO: u8 = 0;
        const PROMPT: u8 = 1;
        const STALLED: u8 = 2;
        let limits = Limits {
            look: Duration::from_millis(250),
            prompt: Duration::from_secs(1),
            guess: Duration::from_secs(5),
            stalled: Duration::from_secs(60),
            served: Duration::from_secs(20),
            quiet_cap: Duration::from_secs(600),
        };
        let open = "Continue? [y/N] ";
        let shaped = "Project name: ";
        let ended = "Which one?\n";
        let pressed = "Press any key to continue . . .\n";
        let log = "   Compiling dove v0.1.0\n";
        let colon = "Downloading model:\n";
        let upload = "Uploading: ";
        let repl = "sqlite> ";
        let marked = "Ok to proceed? ";
        let secret = "Password: ";
        let answered = "Continue? [y/N] Deploying...";
        #[rustfmt::skip]
        let table: &[(&str, bool, u64, Option<u64>, u8, &str)] = &[
            // A question, and a process reading the answer.
            (open,    true,  1_000,  Some(1_000),  PROMPT,  "asked, reading, a second of nothing"),
            (open,    true,  900,    Some(900),    NO,      "not yet a second"),
            (open,    true,  1_000,  Some(300),    NO,      "reading, but it worked a moment ago: something else is going on"),
            (open,    true,  5_000,  Some(0),      NO,      "reading, and busy the whole time"),
            (open,    true,  1_000,  None,         PROMPT,  "work can't be measured: the read is evidence enough"),
            (shaped,  true,  1_000,  Some(1_000),  PROMPT,  "any prompt shape will do when it is read"),
            (ended,   true,  1_000,  Some(1_000),  PROMPT,  "a question that ended its line, read"),
            (colon,   true,  1_000,  Some(1_000),  PROMPT,  "a colon and a reader"),
            // A question, no reader seen: the text and the stillness must carry it.
            (open,    false, 5_000,  Some(5_000),  PROMPT,  "asked in so many words, five seconds of nothing"),
            (open,    false, 4_900,  Some(4_900),  NO,      "not yet five"),
            (open,    false, 60_000, Some(900),    NO,      "quiet but working is no prompt"),
            (open,    false, 60_000, Some(0),      NO,      "quiet but working is no prompt, however long"),
            (open,    false, 60_000, None,         NO,      "without the read or a measure of work, the text alone is not enough"),
            (shaped,  false, 5_000,  Some(5_000),  NO,      "a colon left open is no question without a reader"),
            (upload,  false, 30_000, Some(30_000), NO,      "`printf 'Uploading: '; curl -s …`: a label before slow work"),
            (repl,    false, 30_000, Some(30_000), NO,      "a `>` left open, nobody seen reading"),
            (marked,  false, 5_000,  Some(5_000),  PROMPT,  "a question mark left open asks"),
            (secret,  false, 5_000,  Some(5_000),  PROMPT,  "a password asked for"),
            (pressed, false, 5_000,  Some(5_000),  PROMPT,  "asks in so many words, though the line ended"),
            (ended,   false, 30_000, Some(30_000), NO,      "a line that ends in `?`, ended, nobody reading: a log line"),
            (colon,   false, 30_000, Some(30_000), NO,      "`Downloading model:` before a slow download is no prompt"),
            // No question.
            (log,     true,  30_000, Some(30_000), NO,      "reading with nothing asked is not a prompt"),
            (answered, false, 30_000, Some(30_000), NO,    "output after the answer, on the question's line: no question"),
            (answered, true,  30_000, Some(30_000), NO,    "the same, a process reading: still no question on screen"),
            (log,     false, 60_000, Some(60_000), STALLED, "a minute of no output and no work"),
            (log,     true,  60_000, Some(60_000), STALLED, "the same, reading: stalled, and said to be reading"),
            (log,     false, 59_000, Some(59_000), NO,      "not yet a minute"),
            (log,     false, 600_000, Some(30_000), NO,     "silent for ten minutes but it worked half a minute ago: a long build"),
            (log,     false, 600_000, Some(0),     NO,      "silent and working"),
            (log,     false, 600_000, None,        NO,      "work can't be measured: silence alone is not a stall"),
            ("",      false, 60_000, Some(60_000), STALLED, "never printed anything"),
            (colon,   false, 60_000, Some(60_000), STALLED, "no prompt, but after a minute of nothing it is a stall"),
            (ended,   false, 60_000, Some(60_000), STALLED, "the same"),
            (answered, false, 60_000, Some(60_000), STALLED, "after a minute of nothing it is a stall"),
        ];
        for &(tail, reading, quiet, idle, what, why) in table {
            let facts = Facts { quiet: Duration::from_millis(quiet), idle: idle.map(Duration::from_millis), tail, reading };
            let kind = match decide(&facts, &limits) {
                None => NO,
                Some(WaitReason::Prompt { reading: read, question }) => {
                    assert_eq!(read, reading, "{why}");
                    assert_eq!(question, tail.trim(), "{why}");
                    PROMPT
                }
                Some(WaitReason::Stalled { quiet: for_, reading: read }) => {
                    assert_eq!((for_, read), (facts.quiet, reading), "{why}");
                    STALLED
                }
                Some(other) => panic!("{why}: the command line never says {other:?}"),
            };
            assert_eq!(kind, what, "{why}: {facts:?}");
        }
    }

    #[test]
    fn the_reasons_say_what_is_asked_and_how_to_go_on() {
        use super::super::Reach;
        let prompt = WaitReason::Prompt { question: "Continue? [y/N]".into(), reading: true };
        assert_eq!(prompt.says("`deploy`"), "`deploy` is waiting for an answer. It asks: Continue? [y/N]");
        let next = prompt.next(Reach::Service("deploy"));
        assert!(
            next.starts_with("Answer it with {\"op\": \"send\", \"name\": \"deploy\", \"input\": \"…\"}, or `stop` it and run it again"),
            "{next}"
        );
        assert!(next.ends_with("If only the user can answer, `ask` them, quoting the question."), "{next}");
        let closed = prompt.next(Reach::Stopped);
        assert!(closed.starts_with("Nobody can answer here: this command's stdin is closed, so it was stopped."), "{closed}");
        assert!(closed.contains("start it with the `service` tool and answer with `send`"), "{closed}");

        let guess = WaitReason::Prompt { question: "Continue? [y/N]".into(), reading: false };
        assert!(guess.says("It").starts_with("It looks like it is waiting for an answer"), "{}", guess.says("It"));
        assert!(guess.next(Reach::Service("deploy")).ends_with("If it is only slow, `wait` again: this is reported once."));
        assert!(guess.next(Reach::Kept("deploy")).contains("It keeps running as service `deploy`"));

        let stalled = WaitReason::Stalled { quiet: Duration::from_secs(75), reading: false };
        assert_eq!(
            stalled.says("`web`"),
            "`web` looks stalled: no output for 1m15s, and no work on this machine since (no CPU time, no new process). \
             It may be waiting on something elsewhere (a server, a database, another machine) or on a lock, or be stuck."
        );
        assert!(
            stalled
                .next(Reach::Service("web"))
                .starts_with("It is still running. If what it waits on is slow, or it is meant to sit silent, `wait` again")
        );
        assert!(stalled.next(Reach::Kept("web")).starts_with("It keeps running as service `web`: `service wait` to keep waiting for it"));
        let reading = WaitReason::Stalled { quiet: Duration::from_secs(75), reading: true };
        assert!(reading.says("It").ends_with("or be stuck. It is reading its input, with no question on screen."));
        assert!(reading.next(Reach::Service("web")).ends_with("If it waits for input, `send` it to `web`."));
    }
}
