//! Colour for build output that has none of its own. Compilers only colour
//! their output on a terminal, so ninja's `[142/388]`, `FAILED:`, the
//! location and severity of a diagnostic and its caret line get [`Role`]s
//! here, which the build pane maps to theme colours.

use std::ops::Range;

/// What a stretch of a log line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Progress counters, CMake's `-- ` status lines.
    Muted,
    /// The important part of a line: a failed target, a diagnostic's message.
    Strong,
    /// A `file:line:col`.
    Location,
    /// `error:`, `FAILED:`, `--- FAIL`, and a diagnostic's caret.
    Error,
    Warning,
    Note,
    /// cargo's `Compiling`, go's `ok` and `--- PASS`.
    Success,
}

/// A stretch of a line in one role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paint {
    pub range: Range<usize>,
    pub role: Role,
    /// Severity words and `FAILED:` are bold.
    pub bold: bool,
}

/// A line's roles and whether it reports a failure (the pane marks those
/// lines in the margin).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Painted {
    pub spans: Vec<Paint>,
    pub failure: bool,
}

impl Painted {
    fn push(&mut self, range: Range<usize>, role: Role, bold: bool) {
        if !range.is_empty() {
            self.spans.push(Paint { range, role, bold });
        }
    }
}

const SEVERITIES: [(&str, Role); 5] = [
    ("fatal error", Role::Error),
    ("error", Role::Error),
    ("warning", Role::Warning),
    ("note", Role::Note),
    ("help", Role::Note),
];

const CARGO_VERBS: [&str; 12] = [
    "Compiling",
    "Checking",
    "Finished",
    "Running",
    "Fresh",
    "Downloading",
    "Downloaded",
    "Updating",
    "Locking",
    "Documenting",
    "Doc-tests",
    "Building",
];

/// The roles in `line` (plain text, no escape sequences).
pub fn paint(line: &str) -> Painted {
    let mut painted = Painted::default();
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();

    // Ninja's `[142/388] ` and make's `[ 42%] `.
    if line.starts_with('[')
        && let Some(close) = line.find("] ")
        && line[1..close].bytes().all(|b| b.is_ascii_digit() || b == b'/' || b == b'%' || b == b' ')
    {
        painted.push(0..close + 2, Role::Muted, false);
        return painted;
    }
    if let Some(rest) = line.strip_prefix("FAILED: ") {
        painted.push(0..8, Role::Error, true);
        painted.push(8..8 + rest.len(), Role::Strong, false);
        painted.failure = true;
        return painted;
    }
    if line.starts_with("-- ") {
        painted.push(0..line.len(), Role::Muted, false);
        return painted;
    }
    for (prefix, role) in [("CMake Error", Role::Error), ("CMake Warning", Role::Warning), ("CMake Deprecation Warning", Role::Warning)] {
        if line.starts_with(prefix) {
            painted.push(0..prefix.len(), role, true);
            painted.failure = role == Role::Error;
            return painted;
        }
    }
    // go test.
    for (prefix, role) in [("--- FAIL", Role::Error), ("FAIL", Role::Error), ("--- PASS", Role::Success), ("ok  ", Role::Success)] {
        if trimmed.starts_with(prefix) {
            painted.push(indent..indent + prefix.len(), role, true);
            painted.failure = role == Role::Error;
            return painted;
        }
    }
    // cargo's status lines: `   Compiling dove v0.1.0`.
    if indent > 0
        && let Some(verb) = CARGO_VERBS.iter().find(|verb| {
            trimmed
                .strip_prefix(**verb)
                .is_some_and(|rest| rest.starts_with(' ') || rest.is_empty())
        })
    {
        painted.push(indent..indent + verb.len(), Role::Success, true);
        return painted;
    }
    // A caret line: `      |         ^~~~~` or `        ^~~~~`.
    let excerpt = trimmed.strip_prefix('|').map(str::trim_start).unwrap_or(trimmed);
    if indent > 0 && excerpt.starts_with(['^', '~']) {
        let start = line.len() - excerpt.len();
        let end = start + excerpt.find(|c: char| c != '^' && c != '~').unwrap_or(excerpt.len());
        painted.push(start..end, Role::Error, false);
        return painted;
    }
    diagnostic(line, &mut painted);
    painted
}

/// `location: severity: message` (gcc, clang), `location(l,c): severity CODE:
/// message` (MSVC) or `severity[CODE]: message` (cargo without colour).
fn diagnostic(line: &str, painted: &mut Painted) {
    for (word, role) in SEVERITIES {
        // gcc and clang: `path:13:9: error: message`.
        let marker_at = line
            .match_indices(word)
            .find(|(at, _)| {
                let before = &line[..*at];
                let after = &line[at + word.len()..];
                (before.ends_with(": ") || before.is_empty() || before.ends_with("): ") || before.ends_with(" : "))
                    && (after.starts_with(':') || after.starts_with('[') || after.starts_with(' '))
            })
            .map(|(at, _)| at);
        let Some(at) = marker_at else {
            continue;
        };
        let after = &line[at + word.len()..];
        // `error` must be followed by `:`, `[CODE]:` or ` CODE:`.
        let Some(colon) = after.find(": ").or_else(|| after.ends_with(':').then_some(after.len() - 1)) else {
            continue;
        };
        let head = &after[..colon];
        if !(head.is_empty()
            || (head.starts_with('[') && head.ends_with(']'))
            || (head.starts_with(' ') && head[1..].bytes().all(|b| b.is_ascii_alphanumeric())))
        {
            continue;
        }
        if at > 0 {
            // The location, without the `: ` before the severity.
            let location_end = line[..at].trim_end_matches([':', ' ']).len();
            painted.push(0..location_end, Role::Location, false);
        }
        let word_end = at + word.len() + colon + 1;
        painted.push(at..word_end, role, true);
        painted.push(word_end..line.len(), Role::Strong, false);
        painted.failure = role == Role::Error;
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(line: &str) -> Vec<(&str, Role)> {
        paint(line)
            .spans
            .into_iter()
            .map(|paint| (&line[paint.range], paint.role))
            .collect()
    }

    #[test]
    fn ninja_lines() {
        assert_eq!(
            roles("[139/388] Building CXX object src/render/CMakeFiles/render.dir/device.cpp.o"),
            vec![("[139/388] ", Role::Muted)]
        );
        let failed = paint("FAILED: src/render/CMakeFiles/render.dir/queue.cpp.o");
        assert!(failed.failure);
        assert_eq!(failed.spans.iter().map(|paint| paint.bold).collect::<Vec<_>>(), vec![true, false]);
    }

    #[test]
    fn gcc_diagnostic() {
        let line = "src/render/queue.cpp:13:9: error: no matching member function for call to 'flush'";
        let painted = paint(line);
        assert!(painted.failure);
        assert_eq!(
            roles(line),
            vec![
                ("src/render/queue.cpp:13:9", Role::Location),
                ("error:", Role::Error),
                (" no matching member function for call to 'flush'", Role::Strong),
            ]
        );
        assert_eq!(
            roles("a.cpp:3:1: warning: unused [-Wunused]")[1],
            ("warning:", Role::Warning)
        );
    }

    #[test]
    fn msvc_and_cargo_diagnostics() {
        assert_eq!(
            roles(r"C:\k\queue.cpp(13,9): error C2039: 'flush': is not a member")[1],
            ("error C2039:", Role::Error)
        );
        assert_eq!(
            roles("error[E0425]: cannot find value `x` in this scope")[0],
            ("error[E0425]:", Role::Error)
        );
        assert_eq!(roles("error: could not compile `dove`")[0], ("error:", Role::Error));
        // Prose that mentions an error is left alone.
        assert!(roles("1 warning and 1 error generated.").is_empty());
    }

    #[test]
    fn carets_and_status() {
        assert_eq!(roles("      |         ^~~~~"), vec![("^~~~~", Role::Error)]);
        assert_eq!(roles("   Compiling dove v0.1.0"), vec![("Compiling", Role::Success)]);
        assert_eq!(roles("--- FAIL: TestSubmit (0.00s)")[0], ("--- FAIL", Role::Error));
        assert_eq!(roles("-- Configuring done (0.4s)"), vec![("-- Configuring done (0.4s)", Role::Muted)]);
    }
}
