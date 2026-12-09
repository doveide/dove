//! Commands that only wait or look (`sleep 120; echo waited`, a loop that
//! sleeps until a log line shows up, `tail` of a log): they change no file,
//! so settled checks stay settled ([`super::settled`]), and a long sleep
//! gets a note to wait on the thing itself.

use std::sync::LazyLock;

use dove_llm::{Content, Json, ToolResultMessage};
use regex::Regex;

use super::settled::REMINDER;

/// Slept this long or more, a command gets [`NOTE`].
const LONG_SLEEP_SECS: f64 = 30.0;

/// The note, after the result of a long sleep.
const NOTE: &str = "\n\n<system-reminder reason=\"sleep\">Nothing moves forward while you sleep: wait on \
     the thing itself (`service wait` for a service, or a command that ends when the work does, with a timeout) \
     instead.</system-reminder>";

/// Redirections that write no file: to the null device, or one stream into
/// another.
static HARMLESS_REDIRECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[&\d]?>>?\s*(&\d|/dev/null\b|nul\b)").expect("redirect pattern"));

/// Where a command line splits into simple commands.
static SEPARATOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&&|\|\||[;|&\n]").expect("separator pattern"));

/// Programs that only wait or look at things.
const LOOKS: [&str; 30] = [
    "sleep",
    "start-sleep",
    "wait",
    "echo",
    "printf",
    "cat",
    "head",
    "tail",
    "ls",
    "dir",
    "pwd",
    "wc",
    "grep",
    "egrep",
    "rg",
    "date",
    "true",
    "false",
    "test",
    "[",
    "ps",
    "pgrep",
    "jobs",
    "tasklist",
    "uptime",
    "stat",
    "du",
    "df",
    "get-content",
    "get-process",
];

/// Words that open or continue a compound command; what follows them is
/// the command (`do sleep 5`, `while ! grep -q ready log`).
const KEYWORDS: [&str; 10] = ["!", "{", "do", "then", "else", "elif", "if", "while", "until", "time"];

/// The seconds `command` sleeps when it only waits or looks: `Some(0.0)`
/// for one that doesn't sleep, infinity for a loop that sleeps (it polls
/// for as long as it takes). `None` when it may change something: another
/// program, a redirection into a file, command substitution.
pub(super) fn idle_seconds(command: &str) -> Option<f64> {
    let command = HARMLESS_REDIRECT.replace_all(command, "");
    if command.contains('>') || command.contains('`') || command.contains("<<") || command.replace("$((", "").contains("$(") {
        return None;
    }
    let (mut slept, mut sleeps, mut looped) = (0.0, false, false);
    for segment in SEPARATOR.split(&command) {
        let mut words = segment.split_whitespace().peekable();
        while let Some(word) = words.peek() {
            looped |= matches!(*word, "while" | "until");
            if !KEYWORDS.contains(word) {
                break;
            }
            words.next();
        }
        // Bare assignments, before a command or alone (`n=0`).
        while words.peek().is_some_and(|word| word.split_once('=').is_some_and(|(name, _)| is_name(name))) {
            words.next();
        }
        let Some(program) = words.next() else { continue };
        let program = program.to_ascii_lowercase();
        match program.as_str() {
            "done" | "fi" | "esac" | "}" => continue,
            "for" => {
                looped = true;
                continue;
            }
            "git" => {
                if !words.next().is_some_and(|sub| matches!(sub, "status" | "diff" | "log" | "show")) {
                    return None;
                }
            }
            "sleep" | "start-sleep" => {
                sleeps = true;
                slept += sleep_seconds(&program, words);
            }
            _ if LOOKS.contains(&program.as_str()) => {}
            _ => return None,
        }
    }
    Some(if sleeps && looped { f64::INFINITY } else { slept })
}

/// [`NOTE`] on the result of every bash call that only sleeps, for
/// [`LONG_SLEEP_SECS`] or more (or in a loop), unless the checks-passed
/// reminder is already on it: then the advice is to reply, not to wait.
pub(super) fn note(calls: &[(String, String, Json)], results: &mut [ToolResultMessage]) {
    for ((_, name, args), result) in calls.iter().zip(results.iter_mut()) {
        let command = args.get("command").and_then(Json::as_str).unwrap_or_default();
        let reminded = result.content.iter().any(|block| matches!(block, Content::Text { text, .. } if text.contains(REMINDER)));
        if name == "bash" && !reminded && idle_seconds(command).is_some_and(|slept| slept >= LONG_SLEEP_SECS) {
            result.content.push(Content::Text { text: NOTE.into(), text_signature: None });
        }
    }
}

/// The seconds one `sleep 1.5`, `sleep 2m`, `Start-Sleep -Seconds 30` or
/// `Start-Sleep -Milliseconds 500` waits.
fn sleep_seconds<'a>(program: &str, args: impl Iterator<Item = &'a str>) -> f64 {
    let mut scale = 1.0;
    let mut total = 0.0;
    for arg in args {
        let arg = arg.to_ascii_lowercase();
        if program == "start-sleep" && arg.starts_with("-m") {
            scale = 0.001;
        }
        let (number, unit) = arg.split_at(arg.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(arg.len()));
        let unit = match unit {
            "" | "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "d" => 86_400.0,
            _ => continue,
        };
        total += number.parse::<f64>().unwrap_or(0.0) * unit * scale;
    }
    total
}

fn is_name(word: &str) -> bool {
    word.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn sleeps_and_looks_are_idle_and_anything_else_is_not() {
        for (command, slept) in [
            ("sleep 120; echo waited", Some(120.0)),
            ("sleep 2m", Some(120.0)),
            ("sleep 1.5 && tail -20 build.log 2>/dev/null", Some(1.5)),
            ("Start-Sleep -Seconds 45", Some(45.0)),
            ("Start-Sleep -Milliseconds 500", Some(0.5)),
            ("until grep -q Ready server.log; do sleep 5; done", Some(f64::INFINITY)),
            ("for i in 1 2 3; do sleep 10; echo $i; done", Some(f64::INFINITY)),
            ("n=0; git status && git diff --stat", Some(0.0)),
            ("cat log | grep -c ERROR 2>&1", Some(0.0)),
            ("sleep 60; python -m pytest -q", None),
            ("sleep 30 && echo done > flag", None),
            ("echo $(rm -rf out)", None),
            ("git checkout -- src", None),
            ("black src", None),
        ] {
            assert_eq!(idle_seconds(command), slept, "{command}");
        }
    }

    #[test]
    fn long_sleeps_get_the_note() {
        let call = |command: &str| ("id".to_owned(), "bash".to_owned(), serde_json::json!({ "command": command }));
        let calls = [
            call("sleep 200; echo waited"),
            call("sleep 5"),
            call("while true; do sleep 1; done"),
            call("sleep 300 && make"),
            call("sleep 60"),
        ];
        let mut results: Vec<ToolResultMessage> = (0..calls.len())
            .map(|_| ToolResultMessage {
                tool_call_id: "id".into(),
                tool_name: "bash".into(),
                content: vec![Content::Text { text: "waited".into(), text_signature: None }],
                is_error: false,
                timestamp: 0,
            })
            .collect();
        // The checks-passed reminder says to reply: no advice on how to wait.
        results[4].content.push(Content::Text { text: REMINDER.into(), text_signature: None });
        note(&calls, &mut results);
        let noted: Vec<bool> = results
            .iter()
            .map(|result| result.content.last().is_some_and(|block| matches!(block, Content::Text { text, .. } if text == NOTE)))
            .collect();
        assert_eq!(noted, [true, false, true, false, false]);
    }
}
