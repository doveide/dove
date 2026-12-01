//! Go: `go build` and `go vet` print `file.go:line:col: message`; `go test
//! -json` wraps every line in an event, so a test's `file_test.go:12: got 1`
//! lines (relative to the package's folder) are only problems once that
//! test failed.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{Parser, Raw, Tool};
use crate::{BuildEvent, Diagnostic, Severity};

/// A `file.go:line[:col]: message` line (indented in test output, `vet: `
/// in front for vet's type errors).
pub(super) fn parse(line: &str, tool: Tool) -> Option<Raw<'_>> {
    let trimmed = line.trim_start();
    let trimmed = trimmed.strip_prefix("vet: ").unwrap_or(trimmed);
    let at = trimmed.find(".go:")?;
    let file = &trimmed[..at + 3];
    if file.contains(char::is_whitespace) {
        return None;
    }
    let rest = &trimmed[at + 4..];
    let (numbers, message) = rest.split_once(": ")?;
    let (line_no, col) = match numbers.split_once(':') {
        Some((line_no, col)) => (line_no.parse().ok()?, col.parse().ok()?),
        None => (numbers.parse().ok()?, 0),
    };
    let (severity, source) = match tool {
        Tool::GoVet => (Severity::Warning, "vet"),
        Tool::GoTest if line.starts_with(char::is_whitespace) => (Severity::Error, "go test"),
        _ => (Severity::Error, "go"),
    };
    Some(Raw {
        file: Some(file),
        line: line_no,
        col,
        end: None,
        severity,
        code: None,
        message: message.trim_end().to_owned(),
        source,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TestEvent {
    action: String,
    package: Option<String>,
    import_path: Option<String>,
    test: Option<String>,
    output: Option<String>,
}

/// What `go test -json` parsing remembers between lines.
#[derive(Default)]
pub(super) struct TestState {
    /// The module folder and path, from `go.mod`.
    module: Option<(PathBuf, String)>,
    /// Problems printed by each running test, kept until it passes or fails.
    pending: HashMap<(String, String), Vec<Diagnostic>>,
}

impl TestState {
    pub(super) fn new(cwd: &Path) -> Self {
        let module = cwd.ancestors().find_map(|dir| {
            let manifest = std::fs::read_to_string(dir.join("go.mod")).ok()?;
            let path = manifest
                .lines()
                .find_map(|line| line.trim().strip_prefix("module "))?
                .trim()
                .trim_matches('"')
                .to_owned();
            Some((dir.to_path_buf(), path))
        });
        Self {
            module,
            pending: HashMap::new(),
        }
    }

    /// The folder of the package with import path `package`.
    fn package_dir(&self, package: &str, cwd: &Path) -> PathBuf {
        match &self.module {
            Some((dir, module)) => match package.strip_prefix(module.as_str()) {
                Some(rest) => dir.join(rest.trim_start_matches('/')),
                None => cwd.to_path_buf(),
            },
            None => cwd.to_path_buf(),
        }
    }
}

/// Handle one `go test -json` event; `false` when `line` is not one.
pub(super) fn test_event(parser: &mut Parser, line: &str, out: &mut Vec<BuildEvent>) -> bool {
    let Ok(event) = serde_json::from_str::<TestEvent>(line) else {
        return false;
    };
    let package = event.package.or(event.import_path).unwrap_or_default();
    let key = event.test.map(|test| (package.clone(), test));
    match event.action.as_str() {
        "output" | "build-output" => {
            let Some(output) = event.output else {
                return true;
            };
            let text = output.trim_end_matches(['\n', '\r']);
            // -json implies -v; the run bookkeeping is noise in the log.
            let trimmed = text.trim_start();
            if ["=== RUN", "=== PAUSE", "=== CONT", "=== NAME"]
                .iter()
                .any(|prefix| trimmed.starts_with(prefix))
            {
                return true;
            }
            out.push(BuildEvent::Line(text.to_owned()));
            let plain = crate::ansi::strip(text);
            let Some(raw) = parse(&plain, Tool::GoTest) else {
                return true;
            };
            match key {
                Some(key) => {
                    let dir = parser.go_test.package_dir(&key.0, parser.paths.base());
                    let diagnostic = parser.resolve(raw, Some(&dir));
                    parser.go_test.pending.entry(key).or_default().push(diagnostic);
                }
                // Compile errors: relative to where `go test` ran.
                None => {
                    let diagnostic = parser.resolve(raw, None);
                    out.push(BuildEvent::Diagnostic(diagnostic));
                }
            }
        }
        "fail" => {
            if let Some(diagnostics) = key.and_then(|key| parser.go_test.pending.remove(&key)) {
                out.extend(diagnostics.into_iter().map(BuildEvent::Diagnostic));
            }
        }
        "pass" | "skip" => {
            if let Some(key) = key {
                parser.go_test.pending.remove(&key);
            }
        }
        _ => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::parse::run;

    fn cwd() -> PathBuf {
        std::env::temp_dir().join("dove-build-tests").join("kestrel-go")
    }

    #[test]
    fn go_build() {
        let output = "\
# example.com/kestrel/render
render/queue.go:13:9: q.flush undefined (type *Queue has no field or method flush, but does have method flushLocked)
./render/device.go:88:31: undefined: VK_QUEUE_FAMILY
render/queue.go:18: missing return";
        let (_, diagnostics, _) = run(Tool::Go, &cwd(), output);
        assert_eq!(diagnostics.len(), 3);
        assert_eq!((diagnostics[0].line, diagnostics[0].col), (13, 9));
        assert!(
            diagnostics[0].message.starts_with("q.flush undefined (type *Queue"),
            "{}",
            diagnostics[0].message
        );
        assert!(
            diagnostics[1]
                .path
                .as_deref()
                .is_some_and(|path| path.ends_with(Path::new("render/device.go")))
        );
        assert_eq!(diagnostics[1].severity, Severity::Error);
        assert_eq!((diagnostics[2].line, diagnostics[2].col), (18, 0));
    }

    #[test]
    fn go_vet() {
        let output = "\
# example.com/kestrel/render
# [example.com/kestrel/render]
render/queue.go:22:2: fmt.Printf format %d has arg name of wrong type string
vet: render/fence.go:141:12: declared and not used: fence";
        let (_, diagnostics, _) = run(Tool::GoVet, &cwd(), output);
        assert_eq!(diagnostics.len(), 2);
        assert!(diagnostics.iter().all(|d| d.severity == Severity::Warning && d.source == "vet"));
        assert_eq!(diagnostics[1].message, "declared and not used: fence");
    }

    #[test]
    fn go_test_json() {
        let output = r#"{"Time":"2026-11-10T10:00:00Z","Action":"start","Package":"example.com/kestrel/render"}
{"Time":"2026-11-10T10:00:00Z","Action":"run","Package":"example.com/kestrel/render","Test":"TestSubmit"}
{"Time":"2026-11-10T10:00:00Z","Action":"output","Package":"example.com/kestrel/render","Test":"TestSubmit","Output":"=== RUN   TestSubmit\n"}
{"Time":"2026-11-10T10:00:00Z","Action":"output","Package":"example.com/kestrel/render","Test":"TestSubmit","Output":"    queue_test.go:12: got 1 batches, want 2\n"}
{"Time":"2026-11-10T10:00:00Z","Action":"output","Package":"example.com/kestrel/render","Test":"TestSubmit","Output":"--- FAIL: TestSubmit (0.00s)\n"}
{"Time":"2026-11-10T10:00:00Z","Action":"fail","Package":"example.com/kestrel/render","Test":"TestSubmit","Elapsed":0}
{"Time":"2026-11-10T10:00:00Z","Action":"run","Package":"example.com/kestrel/render","Test":"TestFence"}
{"Time":"2026-11-10T10:00:00Z","Action":"output","Package":"example.com/kestrel/render","Test":"TestFence","Output":"    fence_test.go:30: waited 3ms\n"}
{"Time":"2026-11-10T10:00:00Z","Action":"pass","Package":"example.com/kestrel/render","Test":"TestFence","Elapsed":0}
{"Time":"2026-11-10T10:00:00Z","Action":"output","Package":"example.com/kestrel/render","Output":"FAIL\n"}
{"Time":"2026-11-10T10:00:00Z","Action":"fail","Package":"example.com/kestrel/render","Elapsed":0.01}"#;
        let (lines, diagnostics, _) = run(Tool::GoTest, &cwd(), output);
        assert_eq!(
            lines,
            vec![
                "    queue_test.go:12: got 1 batches, want 2",
                "--- FAIL: TestSubmit (0.00s)",
                "    fence_test.go:30: waited 3ms",
                "FAIL",
            ]
        );
        // Only the failed test's line is a problem; the passing test's log is not.
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].message, "got 1 batches, want 2");
        assert_eq!(diagnostics[0].source, "go test");
        assert_eq!(diagnostics[0].line, 12);
        assert!(
            diagnostics[0]
                .path
                .as_deref()
                .is_some_and(|path| path.ends_with(Path::new("queue_test.go")))
        );
    }

    #[test]
    fn package_folders_come_from_go_mod() {
        let state = TestState {
            module: Some((PathBuf::from("/src/kestrel"), "example.com/kestrel".into())),
            pending: HashMap::new(),
        };
        assert_eq!(
            state.package_dir("example.com/kestrel/render", Path::new("/src/kestrel")),
            PathBuf::from("/src/kestrel/render")
        );
    }
}
