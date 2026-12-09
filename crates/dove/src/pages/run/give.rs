//! What the Run view hands to the AI and to agents, in words: a paused
//! program's state ("Explain this state", "Give this state to an agent"),
//! a running program ("Give this run to an agent"), a crash, a failed
//! build and a task's warnings. The snapshots are plain data taken from the
//! stores, so the prompts can be read (and tested) without them.

use std::{fmt::Write as _, path::Path};

use crate::panes::debug::store::{ConsoleLine, DebugStore, LineKind, Status};

/// Console lines a snapshot keeps (the newest).
const CONSOLE_TAIL: usize = 40;
/// Variables a snapshot keeps.
const MAX_VARIABLES: usize = 60;
/// Frames a snapshot keeps.
const MAX_FRAMES: usize = 24;

/// A paused program, as the inspector shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paused {
    /// "dove · debug build".
    pub program: String,
    /// "breakpoint", "step", "exception", "pause".
    pub reason: String,
    /// The adapter's words for the stop (an exception's text).
    pub detail: Option<String>,
    pub thread: Option<String>,
    /// Top first: the function and "path:line" when it has a source.
    pub frames: Vec<(String, Option<String>)>,
    /// The selected frame's index in `frames`.
    pub frame: usize,
    /// Name, value and type, indented by depth.
    pub variables: Vec<(usize, String, String, Option<String>)>,
    /// Expression and its value (or why it has none).
    pub watches: Vec<(String, String)>,
    pub console: Vec<String>,
}

impl Paused {
    /// Read the paused session of `store`; `None` unless it is paused.
    pub fn read(store: &DebugStore, program: &str, root: &Path) -> Option<Self> {
        let live = store.live()?;
        let Status::Paused { reason, text } = &live.status else { return None };
        let frames = live
            .frames
            .iter()
            .take(MAX_FRAMES)
            .map(|frame| {
                let place = frame.source.as_ref().and_then(|source| source.path.as_deref()).map(|path| {
                    let path = Path::new(path);
                    let shown = path.strip_prefix(root).unwrap_or(path);
                    format!("{}:{}", shown.display(), frame.line)
                });
                (frame.name.clone(), place)
            })
            .collect();
        let variables = store
            .local_rows()
            .into_iter()
            .filter(|row| !row.header)
            .take(MAX_VARIABLES)
            .map(|row| (row.depth, row.name.to_string(), row.value.to_string(), row.type_.map(|type_| type_.to_string())))
            .collect();
        let watches = store.watch_rows().into_iter().filter(|row| row.depth == 0).map(|row| (row.name.to_string(), row.value.to_string())).collect();
        Some(Self {
            program: program.to_owned(),
            reason: reason.to_string(),
            detail: text.as_ref().map(ToString::to_string),
            thread: live.thread_long().map(|thread| thread.to_string()),
            frames,
            frame: live.frame,
            variables,
            watches,
            console: console_tail(store.console().iter()),
        })
    }

    /// "gutter.rs:47": where the selected frame is.
    pub fn place(&self) -> Option<String> {
        let (_, place) = self.frames.get(self.frame)?;
        let place = place.as_ref()?;
        Some(Path::new(place).file_name().map_or_else(|| place.clone(), |name| name.to_string_lossy().into_owned()))
    }

    /// What the agent gets, in one line: "gutter.rs:47 · call stack · 6
    /// variables · 2 watches · console output".
    pub fn includes(&self) -> String {
        let mut parts = Vec::new();
        if let Some(place) = self.place() {
            parts.push(place);
        }
        if !self.frames.is_empty() {
            parts.push("call stack".to_owned());
        }
        let variables = self.variables.iter().filter(|(depth, ..)| *depth == 0).count();
        if variables > 0 {
            parts.push(plural(variables, "variable"));
        }
        if !self.watches.is_empty() {
            parts.push(plural(self.watches.len(), "watch"));
        }
        if !self.console.is_empty() {
            parts.push("console output".to_owned());
        }
        parts.join(" · ")
    }

    /// The state in words, for a model or an agent.
    pub fn describe(&self) -> String {
        let mut text = String::new();
        let _ = write!(text, "The program `{}` is paused in the debugger ({}", self.program, self.reason);
        if let Some(thread) = &self.thread {
            let _ = write!(text, ", {thread}");
        }
        text.push_str(").\n");
        if let Some(detail) = &self.detail {
            let _ = writeln!(text, "The debugger says: {detail}");
        }
        if !self.frames.is_empty() {
            text.push_str("\nCall stack (top first; > marks the frame being looked at):\n");
            for (ix, (name, place)) in self.frames.iter().enumerate() {
                let mark = if ix == self.frame { ">" } else { " " };
                let _ = match place {
                    Some(place) => writeln!(text, "{mark} {name}  at {place}"),
                    None => writeln!(text, "{mark} {name}"),
                };
            }
        }
        if !self.variables.is_empty() {
            text.push_str("\nVariables of that frame:\n");
            for (depth, name, value, type_) in &self.variables {
                let indent = "  ".repeat(*depth);
                let _ = match type_ {
                    Some(type_) => writeln!(text, "{indent}{name} = {value}  ({type_})"),
                    None => writeln!(text, "{indent}{name} = {value}"),
                };
            }
        }
        if !self.watches.is_empty() {
            text.push_str("\nWatched expressions:\n");
            for (expression, value) in &self.watches {
                let _ = writeln!(text, "{expression} = {value}");
            }
        }
        if !self.console.is_empty() {
            text.push_str("\nDebug console (newest last):\n```\n");
            for line in &self.console {
                text.push_str(line);
                text.push('\n');
            }
            text.push_str("```\n");
        }
        text
    }
}

/// The console's last lines, expressions marked with "›".
fn console_tail<'a>(lines: impl DoubleEndedIterator<Item = &'a ConsoleLine> + ExactSizeIterator) -> Vec<String> {
    let skip = lines.len().saturating_sub(CONSOLE_TAIL);
    lines
        .skip(skip)
        .map(|line| match line.kind {
            LineKind::Input => format!("› {}", line.text),
            _ => line.text.to_string(),
        })
        .collect()
}

fn plural(count: usize, word: &str) -> String {
    match (count, word) {
        (1, _) => format!("1 {word}"),
        (_, "watch") => format!("{count} watches"),
        _ => format!("{count} {word}s"),
    }
}

/// How the AI answers in the Run view: briefly, in plain words.
pub const EXPLAIN_SYSTEM: &str = "You help a programmer understand their running program inside their code editor. \
Answer in plain words, in two to four short sentences, without headings or lists. Say what the program is doing \
and why the values are what they are; point out anything that looks wrong, or say that nothing does. Name \
variables and files as they appear. Never invent values you were not shown.";

/// "Explain this state": the question about a paused program.
pub fn explain_paused(paused: &Paused, question: Option<&str>) -> String {
    let mut prompt = paused.describe();
    match question {
        Some(question) => {
            let _ = write!(prompt, "\nThe programmer asks: {question}");
        }
        None => prompt.push_str("\nExplain this state: why is the program here, and do the values make sense?"),
    }
    prompt
}

/// "Give this state to an agent": the task's message.
pub fn give_paused(paused: &Paused, question: &str) -> String {
    let mut prompt = String::from("Here is the state of my program, paused in the debugger.\n\n");
    prompt.push_str(&paused.describe());
    let question = question.trim();
    if question.is_empty() {
        prompt.push_str("\nLook into it: find out why it is in this state and whether something is wrong.");
    } else {
        let _ = write!(prompt, "\nMy question: {question}");
    }
    prompt
}

/// A running (or ended) program, for "Give this run to an agent" and the
/// warnings' explanation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunSnapshot {
    pub program: String,
    pub pid: Option<u32>,
    pub running_for: Option<String>,
    pub cpu: Option<f32>,
    pub memory: Option<String>,
    pub warnings: Vec<String>,
    pub output: Vec<String>,
}

impl RunSnapshot {
    pub fn describe(&self) -> String {
        let mut text = format!("The program `{}`", self.program);
        if let Some(pid) = self.pid {
            let _ = write!(text, " is running (pid {pid}");
            if let Some(running_for) = &self.running_for {
                let _ = write!(text, ", for {running_for}");
            }
            text.push(')');
        }
        text.push_str(".\n");
        if let (Some(cpu), Some(memory)) = (self.cpu, &self.memory) {
            let _ = writeln!(text, "It uses {cpu:.0}% CPU and {memory} of memory.");
        }
        if !self.warnings.is_empty() {
            let _ = writeln!(text, "\nWarnings it logged ({}):", self.warnings.len());
            for warning in &self.warnings {
                let _ = writeln!(text, "- {warning}");
            }
        }
        if !self.output.is_empty() {
            text.push_str("\nIts latest output:\n```\n");
            for line in &self.output {
                text.push_str(line);
                text.push('\n');
            }
            text.push_str("```\n");
        }
        text
    }
}

pub fn give_run(run: &RunSnapshot) -> String {
    format!(
        "Here is my program as it runs now.\n\n{}\nLook at what it is doing and at its warnings; tell me what needs attention and fix what is wrong.",
        run.describe()
    )
}

pub fn explain_warnings(run: &RunSnapshot) -> String {
    format!("{}\nExplain these warnings: what causes each, and whether it matters.", run.describe())
}

/// "Explain the crash"; `how` it ended in words ("exit code 101",
/// "signal SIGSEGV"), when known.
pub fn explain_crash(program: &str, how: Option<&str>, panic: Option<(&str, &str)>, output: &[String]) -> String {
    let mut prompt = format!("The program `{program}` crashed");
    if let Some(how) = how {
        let _ = write!(prompt, " with {how}");
    }
    prompt.push_str(".\n");
    if let Some((place, message)) = panic {
        let _ = writeln!(prompt, "It panicked at {place}: {message}");
    }
    if !output.is_empty() {
        prompt.push_str("\nIts last output:\n```\n");
        for line in output {
            prompt.push_str(line);
            prompt.push('\n');
        }
        prompt.push_str("```\n");
    }
    prompt.push_str("\nExplain the crash: what went wrong, and where.");
    prompt
}

/// A build's or task's problems, as "path:line: message" lines.
pub fn problems_list(diagnostics: &[dove_build::Diagnostic], root: &Path) -> String {
    let mut text = String::new();
    for diagnostic in diagnostics {
        let place = diagnostic.path.as_ref().map(|path| {
            let shown = path.strip_prefix(root).unwrap_or(path);
            format!("{}:{}", shown.display(), diagnostic.line)
        });
        let _ = match place {
            Some(place) => writeln!(text, "- {place}: {}", diagnostic.message),
            None => writeln!(text, "- {}", diagnostic.message),
        };
    }
    text
}

/// "Fix with AI" on a failed build, "Fix all 3 with AI" on a task's
/// warnings: the task's message.
pub fn fix_problems(command: &str, failed: bool, diagnostics: &[dove_build::Diagnostic], root: &Path) -> String {
    let what = if failed { "fails with these errors" } else { "reports these warnings" };
    format!(
        "`{command}` {what}:\n\n{}\nFix them, then run `{command}` again to confirm.",
        problems_list(diagnostics, root)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paused() -> Paused {
        Paused {
            program: "dove · debug build".into(),
            reason: "breakpoint".into(),
            detail: None,
            thread: Some("main".into()),
            frames: vec![
                ("spawn::{closure}".into(), Some("crates/dove-git/src/gutter.rs:47".into())),
                ("dove::main".into(), Some("src/main.rs:14".into())),
            ],
            frame: 0,
            variables: vec![
                (0, "debounce".into(), "150ms".into(), Some("Duration".into())),
                (0, "settings".into(), "&Settings { … }".into(), None),
                (1, "gutter.debounce_ms".into(), "150".into(), Some("u64".into())),
            ],
            watches: vec![("edits.len()".into(), "3".into())],
            console: vec!["› debounce.as_millis()".into(), "150".into()],
        }
    }

    #[test]
    fn the_offer_says_what_goes_with_it() {
        assert_eq!(paused().includes(), "gutter.rs:47 · call stack · 2 variables · 1 watch · console output");
        let mut bare = paused();
        bare.watches.clear();
        bare.console.clear();
        bare.variables.truncate(1);
        assert_eq!(bare.includes(), "gutter.rs:47 · call stack · 1 variable");
    }

    #[test]
    fn the_state_names_the_frame_values_and_question() {
        let prompt = give_paused(&paused(), " why do edits pile up here? ");
        assert!(prompt.contains("> spawn::{closure}  at crates/dove-git/src/gutter.rs:47"));
        assert!(prompt.contains("  dove::main  at src/main.rs:14"));
        assert!(prompt.contains("debounce = 150ms  (Duration)"));
        assert!(prompt.contains("  gutter.debounce_ms = 150  (u64)"), "children are indented under their parent");
        assert!(prompt.contains("edits.len() = 3"));
        assert!(prompt.contains("› debounce.as_millis()"));
        assert!(prompt.ends_with("My question: why do edits pile up here?"));
        // No question: the agent is still told what to do.
        assert!(give_paused(&paused(), "  ").contains("Look into it"));
    }

    #[test]
    fn a_crash_prompt_carries_the_panic_and_output() {
        let prompt = explain_crash(
            "dove",
            Some("exit code 101"),
            Some(("crates/dove-git/src/gutter.rs:88", "attempt to subtract with overflow")),
            &["thread 'main' panicked".into()],
        );
        assert!(prompt.starts_with("The program `dove` crashed with exit code 101."));
        assert!(prompt.contains("It panicked at crates/dove-git/src/gutter.rs:88: attempt to subtract with overflow"));
        assert!(prompt.contains("thread 'main' panicked"));
    }

    #[test]
    fn problems_read_relative_to_the_project() {
        let root = Path::new("/code/dove");
        let diagnostics = vec![dove_build::Diagnostic {
            path: Some("/code/dove/crates/vt/parser.rs".into()),
            line: 212,
            col: 5,
            end: None,
            severity: dove_build::Severity::Error,
            code: None,
            message: "use of undeclared crate `osc8`".into(),
            source: "rustc",
            related: Vec::new(),
        }];
        let prompt = fix_problems("cargo build", true, &diagnostics, root);
        assert!(prompt.contains("`cargo build` fails with these errors"));
        assert!(prompt.contains(&format!("- {}:212: use of undeclared crate `osc8`", Path::new("crates/vt/parser.rs").display())));
    }

    #[test]
    fn a_run_snapshot_reads_as_sentences() {
        let run = RunSnapshot {
            program: "dove".into(),
            pid: Some(21844),
            running_for: Some("2m 14s".into()),
            cpu: Some(12.),
            memory: Some("412 MB".into()),
            warnings: vec!["refresh took 182ms".into()],
            output: vec!["INFO ready".into()],
        };
        let text = run.describe();
        assert!(text.starts_with("The program `dove` is running (pid 21844, for 2m 14s)."));
        assert!(text.contains("It uses 12% CPU and 412 MB of memory."));
        assert!(text.contains("- refresh took 182ms"));
    }
}
