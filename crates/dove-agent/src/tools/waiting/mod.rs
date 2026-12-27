//! Is the program a wait is on waiting for a person, and for what?
//!
//! A wait on a process dove started (`service` start and wait, a `bash`
//! command) sees output, a port answering and the exit. A program that has
//! stopped for a person shows none of the three: it is alive and silent.
//! So each of those waits keeps a [`Lookout`] and asks it as it goes; the
//! [`WaitReason`] it returns ends the wait, and its words go into the
//! tool's result and card.
//!
//! The command line is looked at ([`CommandLine`]) and, on Windows, the
//! program's windows ([`Desktop`], on a clock of its own whatever the
//! program prints: [`Lookout::dialog`]). The seam, for a surface this
//! module doesn't look at yet:
//! - a [`Detector`] answers from [`Seen`]: the tree's processes, the stdin
//!   dove holds, how long the program has been quiet and idle, the end of
//!   its output;
//! - it is listed in [`detectors`], before [`CommandLine`], whose stall is
//!   the answer when nothing more specific explains the silence;
//! - a new kind of reason is a variant of [`WaitReason`], with its words in
//!   [`WaitReason::says`], [`WaitReason::next`] and [`WaitReason::brief`]
//!   and its card state in [`WaitReason::card`].
//!
//! One reason comes from no detector, because it is looked for once: when
//! a service's port answers, `service start` asks for its first page
//! ([`first_page`]), and a 5xx there is [`WaitReason::ServesError`].
//!
//! When a silent program counts as waiting is [`Limits`]; tests pass short
//! ones (`Services::with_limits`).

mod command_line;
mod desktop;
#[cfg(all(test, windows))]
mod desktop_tests;
mod served;

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use dove_agent_model::ServiceState;
use dove_os::process::{Census, ProcessTree, Stdin};

use self::desktop::{Desk, Desktop, MEMORY, Memory, Screen};
pub(crate) use self::{
    command_line::{CommandLine, unanswered},
    desktop::watches_windows,
    served::{FirstPage, first_page},
};
use super::{
    computer::{Button, Picture},
    service::duration,
};

/// Why a wait ended on a program that is still running: it waits for
/// someone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitReason {
    /// A command-line program asked a question and waits for the answer.
    Prompt {
        /// The line that asks.
        question: String,
        /// A process of it was seen blocked reading its input. `false`: it
        /// only looks that way (the question, then no output and no work).
        reading: bool,
    },
    /// Nothing to see for a long time: no output for `quiet`, and no work.
    Stalled {
        quiet: Duration,
        /// A process of it is blocked reading its input, with no question
        /// on screen.
        reading: bool,
    },
    /// A window of it asks: a message box, an assertion, an installer's
    /// page (Windows).
    Dialog {
        /// The window, as the `computer` tool names it.
        window: isize,
        title: String,
        /// What it says, a line per piece of text.
        text: String,
        /// The buttons that can be pressed.
        buttons: Vec<Button>,
        /// The window as it looked, where it could be captured.
        picture: Option<Picture>,
        /// Its program runs with more rights than dove (as
        /// administrator): Windows lets dove read the dialog, but not
        /// picture it or press its buttons.
        guarded: bool,
        /// The window did not answer when it was read: the text and the
        /// buttons are what Windows itself knows of it.
        hung: bool,
    },
    /// A server answers its port, and the first page it serves is an
    /// error (a 5xx): it runs, and what it was started for doesn't work.
    ServesError {
        /// `GET http://localhost:5173/ → 500 Internal Server Error`, after
        /// the redirect that led there, if one did.
        response: String,
        status: u16,
        /// The readable part of the error page; empty when it has none.
        excerpt: String,
    },
}

/// Who could answer a waiting program, which decides what the agent is
/// told to do about it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Reach<'a> {
    /// The service of this name: `service send` writes to its stdin.
    Service(&'a str),
    /// A `bash` command, stopped: its stdin was closed all along.
    Stopped,
    /// A `bash` command that keeps running as the service of this name,
    /// its stdin closed.
    Kept(&'a str),
}

/// How a program is kept from asking, in the words of every result that
/// tells the agent to.
const NO_QUESTION: &str = "run it again so that it doesn't ask (a flag such as --yes, a setting, the answer piped in: \
                           `echo y | …`)";

/// What `bash` says of a command that asked `question` and got no answer:
/// it `ended` having read the end of its input, or it ran out of time.
pub(crate) fn unanswered_note(question: &str, ended: bool) -> String {
    if ended {
        format!(
            "It asked `{question}` and nobody answered: this command's stdin is closed, so a program that reads the \
             answer gets the end of its input. If the answer matters, {NO_QUESTION}, or start it with the `service` \
             tool and answer with `send`."
        )
    } else {
        format!(
            "Its last words were a question, `{question}`: it was likely waiting for an answer, which nobody can give \
             here (this command's stdin is closed). To get past it, {NO_QUESTION}, or start it with the `service` tool \
             and answer with `send`."
        )
    }
}

impl WaitReason {
    /// The reason in a few words, for the head of a result: `it is
    /// waiting for an answer`.
    pub fn brief(&self) -> &'static str {
        match self {
            WaitReason::Prompt { reading: true, .. } => "it is waiting for an answer",
            WaitReason::Prompt { reading: false, .. } => "it looks like it is waiting for an answer",
            WaitReason::Stalled { .. } => "it looks stalled",
            WaitReason::Dialog { .. } => desktop::brief(),
            WaitReason::ServesError { .. } => "it serves an error",
        }
    }

    /// What `subject` (`` `web` ``, `It`) is waiting for, as a sentence or
    /// two the agent reads in the tool's result.
    pub fn says(&self, subject: &str) -> String {
        match self {
            WaitReason::Prompt { question, reading: true } => format!("{subject} is waiting for an answer. It asks: {question}"),
            WaitReason::Prompt { question, reading: false } => format!(
                "{subject} looks like it is waiting for an answer: it has printed nothing and done no work since it \
                 asked: {question}"
            ),
            WaitReason::Stalled { quiet, reading } => {
                let reads = if *reading { " It is reading its input, with no question on screen." } else { "" };
                format!(
                    "{subject} looks stalled: no output for {}, and no work on this machine since (no CPU time, no new \
                     process). It may be waiting on something elsewhere (a server, a database, another machine) or on a \
                     lock, or be stuck.{reads}",
                    duration(*quiet)
                )
            }
            WaitReason::Dialog { .. } => desktop::says(self, subject),
            WaitReason::ServesError { response, excerpt, .. } => {
                let page = if excerpt.is_empty() { String::new() } else { format!("\n{excerpt}") };
                format!("{subject} answers on its port with an error: {response}{page}")
            }
        }
    }

    /// How the agent gets past it, given who can `reach` the program.
    pub(crate) fn next(&self, reach: Reach<'_>) -> String {
        const ASK: &str = "If only the user can answer, `ask` them, quoting the question.";
        match (self, reach) {
            (WaitReason::Prompt { reading, .. }, Reach::Service(name)) => {
                let slow = if *reading { "" } else { " If it is only slow, `wait` again: this is reported once." };
                format!(
                    "Answer it with {{\"op\": \"send\", \"name\": \"{name}\", \"input\": \"…\"}}, or `stop` it and {NO_QUESTION}. \
                     {ASK}{slow}"
                )
            }
            (WaitReason::Prompt { .. }, Reach::Stopped) => format!(
                "Nobody can answer here: this command's stdin is closed, so it was stopped. To get past the question, \
                 {NO_QUESTION}, or start it with the `service` tool and answer with `send`. {ASK}"
            ),
            (WaitReason::Prompt { .. }, Reach::Kept(name)) => format!(
                "Nobody can answer here: this command's stdin is closed. It keeps running as service `{name}`: `service \
                 stop` it and {NO_QUESTION}, or start it with the `service` tool and answer with `send`; if it is only \
                 slow, `service wait` for it. {ASK}"
            ),
            (WaitReason::Stalled { reading, .. }, Reach::Service(name)) => {
                let send = if *reading { format!(" If it waits for input, `send` it to `{name}`.") } else { String::new() };
                format!(
                    "It is still running. If what it waits on is slow, or it is meant to sit silent, `wait` again: a \
                     silence is reported once, and a `wait` given a `timeout` lasts that long whatever the silence. \
                     If it is stuck, read its `logs`, `stop` it, fix the cause and start it again.{send}"
                )
            }
            (WaitReason::Stalled { .. }, Reach::Stopped) => "It was stopped. Fix what it was stuck on and run it again; \
                 start something that is meant to sit silent with the `service` tool."
                .to_owned(),
            (WaitReason::Stalled { .. }, Reach::Kept(name)) => format!(
                "It keeps running as service `{name}`: `service wait` to keep waiting for it, `service logs` to read \
                 it, `service stop` to end it. If it is stuck, stop it, fix the cause and run it again. A command \
                 that is meant to sit silent: give `bash` a `timeout`, and it is waited for that long."
            ),
            (WaitReason::Dialog { .. }, reach) => desktop::next(self, reach),
            (WaitReason::ServesError { .. }, reach) => {
                let fix = match reach {
                    Reach::Service(name) | Reach::Kept(name) => format!(
                        "The start failed, though `{name}` keeps running: read the error (its `logs` have the server's \
                         side of it), fix the cause, then `restart` it, or load the page again if the server rebuilds by \
                         itself."
                    ),
                    Reach::Stopped => "Read the error, fix the cause and run it again.".to_owned(),
                };
                format!("{fix} `ask` the user only when the fix is theirs to decide.")
            }
        }
    }

    /// The state a service's card shows for it.
    pub fn card(&self) -> ServiceState {
        match self {
            WaitReason::Prompt { .. } => ServiceState::Waiting { on: "input".into() },
            WaitReason::Stalled { .. } => ServiceState::Stalled,
            WaitReason::Dialog { .. } => desktop::card(),
            WaitReason::ServesError { status, .. } => ServiceState::ServesError { status: *status },
        }
    }
}

/// When a silent program counts as waiting for someone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// How often a quiet program is looked at; four times less often once
    /// it has been quiet for a while.
    pub look: Duration,
    /// A question last on screen, a process blocked reading the answer,
    /// and no output or work for this long: a prompt. A program prints
    /// its prompt and reads at once, so a second of all three rules out a
    /// line that only precedes more output. A dialog counts once it has
    /// stood for as long.
    pub prompt: Duration,
    /// The same without having seen the read (a shell's `read` on Windows,
    /// Node everywhere): the question and the stillness are all there is,
    /// so it takes longer.
    pub guess: Duration,
    /// No output and no work for this long: stalled. A minute is the
    /// silence `service` already remarks on, and half of what `bash` and
    /// `service wait` wait by default, so the report comes before their
    /// timeout would. Work is CPU time and new processes in the program's
    /// own tree: a compiler or a linker that prints nothing is never
    /// stalled, while a program that waits on another machine, a database
    /// or a lock looks exactly like one that is stuck. So a stall is news,
    /// said once, never an error and never a reason to stop the program,
    /// and a wait that was given its own timeout is not ended by it (a
    /// `bash` call's is, past [`Limits::quiet_cap`]).
    pub stalled: Duration,
    /// A `bash` command that says it serves (a ready line such as Vite's
    /// `Local: http://localhost:5173/`, or a port it named that a process
    /// of its tree listens on) and has printed nothing and done no work for
    /// this long is a server up and waiting for requests: it would hold the
    /// call until its timeout, so it runs on as a service. Long enough for a
    /// server that prints its first page's build a moment after its banner.
    pub served: Duration,
    /// A stall ends even a `bash` call given its own `timeout` once the
    /// command has printed nothing and done no work for this long: the
    /// most any quiet command holds a turn up for.
    pub quiet_cap: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            look: Duration::from_millis(250),
            prompt: Duration::from_secs(1),
            guess: Duration::from_secs(5),
            stalled: Duration::from_secs(60),
            served: Duration::from_secs(20),
            quiet_cap: Duration::from_secs(600),
        }
    }
}

/// One moment of a program some wait is on: what a [`Detector`] decides
/// from.
pub(crate) struct Seen<'a> {
    /// The processes running in its tree (none where they can't be
    /// listed).
    pub pids: &'a [u32],
    /// One of them is stopped by a signal (Unix), as a process is that
    /// reads the terminal from the background.
    pub stopped: bool,
    /// The pipe dove holds to its stdin; `None` when its stdin is closed
    /// (a `bash` command).
    pub stdin: Option<&'a Stdin>,
    /// Since it last printed.
    pub quiet: Duration,
    /// For how long it has done no work (CPU time, processes started) in
    /// its own tree; `None` where that can't be measured (the processes
    /// can't be listed, or one of them can't be asked).
    pub idle: Option<Duration>,
    /// The end of its output without colors: its last line, with no line
    /// end when the program hasn't ended the line.
    pub tail: &'a str,
    pub limits: &'a Limits,
}

/// One way a program waits for a person, looked for while a wait is quiet.
pub(crate) trait Detector: Send {
    /// The reason to end the wait, when `seen` shows the program waiting.
    /// Called every [`Limits::look`]: anything costly belongs behind a
    /// cheap check of `seen`.
    fn detect(&mut self, seen: &Seen<'_>) -> Option<WaitReason>;
}

/// The detectors of one wait, asked in this order; the first reason ends
/// it. A new surface goes before [`CommandLine`].
fn detectors() -> Vec<Box<dyn Detector>> {
    vec![Box::new(CommandLine)]
}

/// One wait's eye on its program: asked on every turn of the wait's loop,
/// it looks every [`Limits::look`] while the program is quiet.
pub(crate) struct Lookout {
    limits: Limits,
    detectors: Vec<Box<dyn Detector>>,
    next: Instant,
    /// The tree at the last look.
    last: Option<(Census, Instant)>,
    /// Since when the tree has done no work, as far as the looks saw.
    idle_since: Option<Instant>,
    /// Its eye on the program's windows, and when it next lists them.
    desktop: Desktop,
    windows: Instant,
    /// The tree at the last listing of its windows, and since when it has
    /// done no work and printed nothing, as far as those listings saw.
    work: Option<(Census, Instant, Instant)>,
}

impl Lookout {
    pub fn new(limits: Limits) -> Self {
        let now = Instant::now();
        Self {
            limits,
            detectors: detectors(),
            next: now,
            last: None,
            idle_since: None,
            desktop: Desktop::default(),
            windows: now,
            work: None,
        }
    }

    /// This lookout for a wait that stops its program on a dialog, as
    /// nobody could answer it once the wait is over: a dialog counts only
    /// once it has stood for [`desktop::STOP_AFTER`] over a program that
    /// did no work and printed nothing all the while.
    pub fn stopping(self) -> Self {
        Self { desktop: Desktop::sure(), ..self }
    }

    /// The dialog the program shows, when one asks and is news: asked on
    /// every turn of the wait's loop, before anything else and whatever
    /// the program prints, it lists the program's windows every
    /// [`Limits::look`]; `quiet` is how long the program has printed
    /// nothing. Reading a window ends by `until` (the wait's deadline) at
    /// the latest. The caller that tells the agent says so
    /// ([`WaitReason::said`]): until then the dialog stays news.
    pub fn dialog(&mut self, tree: &ProcessTree, quiet: Duration, until: Option<Instant>) -> Option<WaitReason> {
        let now = Instant::now();
        if !watches_windows() || now < self.windows {
            return None;
        }
        self.windows = now + self.limits.look;
        let census = tree.census()?;
        self.dialog_at(&Screen, &MEMORY, census, quiet, now, until)
    }

    /// [`Self::dialog`] with the tree as `census` found it at `now`, on
    /// `desk`. Work is measured here, at every listing: the looks at a
    /// quiet program stop once one is reported or let pass, and what they
    /// last saw would make a program at work look idle.
    fn dialog_at(
        &mut self,
        desk: &dyn Desk,
        memory: &Mutex<Memory>,
        census: Census,
        quiet: Duration,
        now: Instant,
        until: Option<Instant>,
    ) -> Option<WaitReason> {
        let still_since = match self.work.take() {
            Some((before, at, since)) if quiet >= self.limits.look && !census.worked_since(&before, now.duration_since(at)) => since,
            // The first listing, or it printed or worked since the last one.
            _ => now,
        };
        let idle = Some(now.duration_since(still_since));
        let found = self.desktop.look_at(desk, memory, now, &census.pids, idle, &self.limits, until);
        self.work = Some((census, now, still_since));
        found
    }

    /// Whether to [`look`](Self::look) now at a program `quiet` for that
    /// long. Costs nothing; output starts the measuring over.
    pub fn due(&mut self, quiet: Duration) -> bool {
        let now = Instant::now();
        if quiet < self.limits.look {
            self.last = None;
            self.idle_since = None;
            self.next = now;
            return false;
        }
        if now < self.next {
            return false;
        }
        let pace = if quiet < self.limits.look * 8 { self.limits.look } else { self.limits.look * 4 };
        self.next = now + pace;
        true
    }

    /// Sample the process tree's current census and update continuous idle
    /// tracking. Call at each [`due`](Self::due) tick.
    pub fn sample(&mut self, tree: &ProcessTree) {
        self.sample_at(tree.census(), Instant::now());
    }

    fn sample_at(&mut self, census: Option<Census>, now: Instant) {
        self.idle_since = match (&census, &self.last) {
            (Some(census), Some((before, at))) if !census.worked_since(before, now.duration_since(*at)) => self.idle_since,
            // The first look, or it worked since the last one.
            (Some(_), _) => Some(now),
            (None, _) => None,
        };
        self.last = census.map(|census| (census, now));
    }

    /// How long the tree has continuously done no work as of its latest
    /// sample; `None` when no census is available (or before the first sample).
    pub fn idle(&self) -> Option<Duration> {
        let (_, at) = self.last.as_ref()?;
        Some(at.saturating_duration_since(self.idle_since?))
    }

    /// The PIDs observed in the latest sample.
    pub fn pids(&self) -> &[u32] {
        self.last.as_ref().map_or(&[], |(census, _)| &census.pids)
    }

    /// Run all detectors against the latest sample.
    pub fn detect(&mut self, stdin: Option<&Stdin>, quiet: Duration, tail: &str) -> Option<WaitReason> {
        let (pids, stopped) = self.last.as_ref().map_or((&[][..], false), |(census, _)| (&census.pids[..], census.stopped));
        let seen = Seen { pids, stopped, stdin, quiet, idle: self.idle(), tail, limits: &self.limits };
        self.detectors.iter_mut().find_map(|detector| detector.detect(&seen))
    }

    /// Look at the program: `Some` ends the wait.
    pub fn look(&mut self, tree: &ProcessTree, stdin: Option<&Stdin>, quiet: Duration, tail: &str) -> Option<WaitReason> {
        self.sample(tree);
        self.detect(stdin, quiet, tail)
    }
}

/// What the tools' tests of waiting programs share.
#[cfg(test)]
pub(crate) mod testing {
    use std::{
        io::{BufRead, Write},
        time::Duration,
    };

    use super::Limits;
    use crate::tools::testing::Harness;

    /// Limits a test doesn't have to sit through.
    pub(crate) const FAST: Limits = Limits {
        look: Duration::from_millis(50),
        prompt: Duration::from_millis(300),
        guess: Duration::from_millis(1200),
        stalled: Duration::from_millis(2500),
        served: Duration::from_millis(1500),
        quiet_cap: Duration::from_secs(60),
    };

    /// [`FAST`] for a test that starts a program slow to start (this test
    /// binary): a stall is never reported.
    pub(crate) const FAST_PROMPTS: Limits = Limits { stalled: Duration::from_secs(3600), ..FAST };

    /// [`FAST`] with margins for a test on a loaded machine, where a shell
    /// may take seconds to start (Git Bash) and a busy loop may get little
    /// of a core for a while: a guess takes 3 s of stillness, a stall 6 s.
    /// For a test that reads what a program printed before it stalled, or
    /// that a working program is not taken for one that waits.
    pub(crate) const PATIENT: Limits = Limits { guess: Duration::from_secs(3), stalled: Duration::from_secs(6), ..FAST };

    /// A bash command line that prints a question and then computes for
    /// eight seconds (longer than [`PATIENT`]'s stall) without reading
    /// anything, and prints `worked`.
    pub(crate) const WORKS: &str =
        "printf 'Continue? [y/N] '; end=$((SECONDS+8)); while [ $SECONDS -lt $end ]; do :; done; echo; echo worked";

    /// A bash command line that prints `one moment`, then nothing, and
    /// does nothing, for two minutes.
    pub(crate) const SLEEPS: &str = "echo one moment; sleep 120";

    /// A program that asks: this test binary run again as [`child`]. It
    /// prints `Continue? [y/N] `, reads a line from its stdin, prints
    /// `answer: <line>` and exits with 0; at the end of input instead, it
    /// prints `no answer` and exits with 3. Returns the harness whose
    /// commands run it, and its bash command line.
    pub(crate) fn asks() -> (Harness, String) {
        asking("ask")
    }

    /// A program that asks twice, the way Go's `fmt.Scanln` reads: a byte
    /// per read. It prints `First? [y/N] `, reads a line, prints `ok` and
    /// at once `Second? [y/N] `, reads a line, prints `answers: <first>
    /// <second>` and exits with 0.
    pub(crate) fn asks_twice() -> (Harness, String) {
        asking("twice")
    }

    /// A server that says nothing of being up: this test binary run again
    /// as [`child`], listening on a port of 127.0.0.1, printing `bound to
    /// 127.0.0.1:<port>` and `pid <its pid>`, then serving nobody for two
    /// minutes.
    pub(crate) fn listens() -> (Harness, String) {
        asking("listen")
    }

    /// A CPU-busy program that prints a server-ready banner and binds a local
    /// port, then burns CPU continuously for five seconds before writing
    /// `job_finished.txt`, printing `ALL DONE`, and exiting 0.
    pub(crate) fn busy_server() -> (Harness, String) {
        asking("busy_server")
    }

    fn asking(how: &str) -> (Harness, String) {
        let mut harness = Harness::new();
        harness.env.push(("DOVE_WAITING_CHILD".to_owned(), how.to_owned()));
        let exe = std::env::current_exe().unwrap().display().to_string().replace('\\', "/");
        (harness, format!("'{exe}' tools::waiting::testing::child --exact --nocapture"))
    }

    /// A line of stdin, read unbuffered, a byte per read.
    fn line_by_bytes() -> String {
        use std::io::Read;
        #[cfg(windows)]
        let owned = {
            use std::os::windows::io::AsHandle;
            std::io::stdin().as_handle().try_clone_to_owned()
        };
        #[cfg(unix)]
        let owned = {
            use std::os::fd::AsFd;
            std::io::stdin().as_fd().try_clone_to_owned()
        };
        let mut input = std::fs::File::from(owned.unwrap());
        let (mut line, mut byte) = (Vec::new(), [0u8; 1]);
        while input.read(&mut byte).unwrap_or(0) == 1 && byte[0] != b'\n' {
            line.push(byte[0]);
        }
        String::from_utf8_lossy(&line).trim().to_owned()
    }

    #[test]
    fn child() {
        let Ok(how) = std::env::var("DOVE_WAITING_CHILD") else { return };
        let say = |text: &str| {
            let mut out = std::io::stdout();
            out.write_all(text.as_bytes()).unwrap();
            out.flush().unwrap();
        };
        if how == "listen" {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            say(&format!("bound to {}\npid {}\n", listener.local_addr().unwrap(), std::process::id()));
            std::thread::sleep(Duration::from_secs(120));
            std::process::exit(0);
        }
        if how == "busy_server" {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            say(&format!("Listening on http://{}\n", listener.local_addr().unwrap()));
            let until = std::time::Instant::now() + Duration::from_secs(5);
            let mut acc = 0u64;
            while std::time::Instant::now() < until {
                for i in 0..10_000u64 {
                    acc = acc.wrapping_add(i.wrapping_mul(i));
                }
                std::hint::black_box(acc);
            }
            drop(listener);
            std::fs::write("job_finished.txt", "done\n").unwrap();
            say("ALL DONE\n");
            std::process::exit(0);
        }
        if how == "twice" {
            say("First? [y/N] ");
            let first = line_by_bytes();
            say("ok\nSecond? [y/N] ");
            let second = line_by_bytes();
            say(&format!("answers: {first} {second}\n"));
            std::process::exit(0);
        }
        say("Continue? [y/N] ");
        let mut line = String::new();
        let read = std::io::stdin().lock().read_line(&mut line).unwrap();
        if read == 0 {
            say("\nno answer\n");
            std::process::exit(3);
        }
        say(&format!("answer: {}\n", line.trim()));
        std::process::exit(0);
    }

    #[test]
    fn lookout_idle_accumulates_at_rest_and_resets_when_working() {
        use std::time::Instant;

        use dove_os::process::Census;

        use super::Lookout;

        let mut lookout = Lookout::new(FAST);
        assert_eq!(lookout.idle(), None);
        assert!(lookout.pids().is_empty());

        let base = Instant::now();
        let census =
            |pids: &[u32], cpu_ms: u64| Census { pids: pids.to_vec(), cpu: Duration::from_millis(cpu_ms), started: None, stopped: false };

        // First sample establishes a baseline (0 ms proven idle).
        lookout.sample_at(Some(census(&[100], 50)), base);
        assert_eq!(lookout.idle(), Some(Duration::ZERO));
        assert_eq!(lookout.pids(), &[100]);

        // No work over 1s and 2s -> idle accumulates monotonically.
        lookout.sample_at(Some(census(&[100], 55)), base + Duration::from_secs(1));
        assert_eq!(lookout.idle(), Some(Duration::from_secs(1)));
        lookout.sample_at(Some(census(&[100], 60)), base + Duration::from_secs(2));
        assert_eq!(lookout.idle(), Some(Duration::from_secs(2)));

        // Heavy CPU burn resets idle to 0.
        lookout.sample_at(Some(census(&[100], 960)), base + Duration::from_secs(3));
        assert_eq!(lookout.idle(), Some(Duration::ZERO));

        // Staying quiet again after work accumulates from the new baseline.
        lookout.sample_at(Some(census(&[100], 960)), base + Duration::from_secs(5));
        assert_eq!(lookout.idle(), Some(Duration::from_secs(2)));

        // Process churn also resets idle.
        lookout.sample_at(Some(census(&[100, 101], 960)), base + Duration::from_secs(6));
        assert_eq!(lookout.idle(), Some(Duration::ZERO));
        assert_eq!(lookout.pids(), &[100, 101]);

        // Unavailable census clears idle rather than claiming stillness.
        lookout.sample_at(None, base + Duration::from_secs(7));
        assert_eq!(lookout.idle(), None);
        assert!(lookout.pids().is_empty());
    }
}
