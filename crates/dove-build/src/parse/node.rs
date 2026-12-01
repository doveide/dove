//! eslint's default ("stylish") output: the file's absolute path on a line
//! of its own, then one indented `line:col  severity  message  rule` line per
//! problem. (tsc's `file(line,col): error TS…` lines go through the MSVC
//! parser.)

use std::path::Path;

use crate::{Diagnostic, Severity};

/// The file a block of eslint problems is about.
pub(super) fn eslint_file(line: &str) -> Option<&str> {
    let line = line.trim_end();
    if line.is_empty() || line.starts_with(char::is_whitespace) || !Path::new(line).is_absolute() {
        return None;
    }
    Path::new(line).is_file().then_some(line)
}

/// `  3:7  error  'x' is assigned a value but never used  no-unused-vars`,
/// without its file.
pub(super) fn eslint_problem(line: &str) -> Option<Diagnostic> {
    if !line.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = line.trim_start();
    let (location, rest) = rest.split_once(char::is_whitespace)?;
    let (line_no, col) = location.split_once(':')?;
    let (line_no, col) = (line_no.parse().ok()?, col.parse().ok()?);
    let rest = rest.trim_start();
    let (severity, rest) = rest.split_once(char::is_whitespace)?;
    let severity = match severity {
        "error" => Severity::Error,
        "warning" => Severity::Warning,
        _ => return None,
    };
    let rest = rest.trim();
    // The rule is after the last run of two or more spaces.
    let (message, code) = match rest.rfind("  ") {
        Some(at) => (rest[..at].trim_end(), Some(rest[at..].trim().to_owned())),
        None => (rest, None),
    };
    Some(Diagnostic {
        path: None,
        line: line_no,
        col,
        end: None,
        severity,
        code,
        message: message.to_owned(),
        source: "eslint",
        related: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{Tool, run};

    #[test]
    fn stylish_problems() {
        let problem = eslint_problem("  3:7   error    'x' is assigned a value but never used  no-unused-vars")
            .expect("a problem");
        assert_eq!((problem.line, problem.col), (3, 7));
        assert_eq!(problem.severity, Severity::Error);
        assert_eq!(problem.message, "'x' is assigned a value but never used");
        assert_eq!(problem.code.as_deref(), Some("no-unused-vars"));
        let problem = eslint_problem("  10:1  warning  Unexpected console statement            no-console")
            .expect("a problem");
        assert_eq!(problem.severity, Severity::Warning);
        assert_eq!(problem.message, "Unexpected console statement");
        assert!(eslint_problem("✖ 2 problems (1 error, 1 warning)").is_none());
    }

    #[test]
    fn stylish_block_with_a_real_file() {
        let dir = std::env::temp_dir().join("dove-build-eslint-test");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("index.js");
        std::fs::write(&file, "const x = 1;\n").expect("temp file");
        let file = crate::paths::canonical(&file);
        let output = format!(
            "\n{}\n  1:7  error  'x' is assigned a value but never used  no-unused-vars\n\n✖ 1 problem (1 error, 0 warnings)\n",
            file.display()
        );
        let (_, diagnostics, _) = run(Tool::Node, &dir, &output);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].path.as_deref(), Some(file.as_path()));
        assert_eq!(diagnostics[0].source, "eslint");
    }

    #[test]
    fn tsc_lines() {
        let (_, diagnostics, _) = run(
            Tool::Node,
            Path::new("/app"),
            "src/app.ts(3,7): error TS2322: Type 'string' is not assignable to type 'number'.",
        );
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code.as_deref(), Some("TS2322"));
        assert_eq!(diagnostics[0].source, "tsc");
        assert_eq!((diagnostics[0].line, diagnostics[0].col), (3, 7));
    }
}
