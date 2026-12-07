//! cargo's `--message-format=json-diagnostic-rendered-ansi`: one JSON
//! object per stdout line. Compiler messages carry rustc's diagnostic (with
//! its human rendering, in colour, for the log); finished artifacts count
//! as progress.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::Parser;
use crate::{BuildEvent, Diagnostic, Related, Severity};

#[derive(Deserialize)]
struct Message {
    reason: String,
    message: Option<RustcDiagnostic>,
}

#[derive(Deserialize)]
struct RustcDiagnostic {
    message: String,
    code: Option<Code>,
    level: String,
    #[serde(default)]
    spans: Vec<RustcSpan>,
    #[serde(default)]
    children: Vec<RustcDiagnostic>,
    rendered: Option<String>,
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

#[derive(Deserialize)]
struct RustcSpan {
    file_name: String,
    line_start: u32,
    line_end: u32,
    column_start: u32,
    column_end: u32,
    is_primary: bool,
    label: Option<String>,
    expansion: Option<Box<Expansion>>,
}

#[derive(Deserialize)]
struct Expansion {
    span: RustcSpan,
}

/// The folder rustc names files relative to: the nearest folder at or above
/// `cwd` whose `Cargo.toml` declares a `[workspace]`, else `cwd`.
pub(super) fn workspace_root(cwd: &Path) -> PathBuf {
    cwd.ancestors()
        .find(|dir| {
            std::fs::read_to_string(dir.join("Cargo.toml"))
                .is_ok_and(|manifest| manifest.lines().any(|line| line.trim() == "[workspace]"))
        })
        .unwrap_or(cwd)
        .to_path_buf()
}

/// Handle one of cargo's JSON lines; `false` when `line` is not one (test
/// binaries print their own output to the same stream).
pub(super) fn message(parser: &mut Parser, line: &str, out: &mut Vec<BuildEvent>) -> bool {
    let Ok(message) = serde_json::from_str::<Message>(line) else {
        return false;
    };
    match message.reason.as_str() {
        "compiler-message" => {
            let Some(diagnostic) = message.message else {
                return true;
            };
            if let Some(rendered) = &diagnostic.rendered {
                for line in rendered.trim_end_matches('\n').lines() {
                    out.push(BuildEvent::Line(line.to_owned()));
                }
            }
            if let Some(diagnostic) = convert(parser, diagnostic) {
                out.push(BuildEvent::Diagnostic(diagnostic));
            }
        }
        "compiler-artifact" => {
            parser.artifacts += 1;
            // Once the bar gave the total, it counts (artifacts leave out
            // build scripts' runs, so the two counts differ).
            if parser.cargo_total.is_none() {
                out.push(BuildEvent::Progress {
                    done: parser.artifacts,
                    total: None,
                });
            }
        }
        // build-script-executed, build-finished: nothing to show.
        _ => {}
    }
    true
}

/// `Building [=====>     ] 148/212: dove-git, gpui`: crates built and in
/// all.
pub fn progress_bar(line: &str) -> Option<(u32, u32)> {
    let rest = line.trim_start().strip_prefix("Building [")?;
    let (_, counts) = rest.split_once(']')?;
    let counts = counts.trim_start();
    let counts = counts.split_once(':').map_or(counts, |(counts, _)| counts);
    let (done, total) = counts.trim().split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

fn level_severity(level: &str) -> Option<Severity> {
    match level {
        "error" | "error: internal compiler error" => Some(Severity::Error),
        "warning" => Some(Severity::Warning),
        "note" => Some(Severity::Note),
        "help" => Some(Severity::Help),
        // "failure-note": "For more information about this error, try …".
        _ => None,
    }
}

/// Whether `diagnostic` only sums up the others ("aborting due to 2
/// previous errors", "3 warnings emitted").
fn is_summary(diagnostic: &RustcDiagnostic) -> bool {
    diagnostic.spans.is_empty()
        && (diagnostic.message.starts_with("aborting due to")
            || diagnostic.message.ends_with("warning emitted")
            || diagnostic.message.ends_with("warnings emitted"))
}

/// The span to point at: the primary one, followed out of macro expansions
/// (`<::core::macros::panic>`) to the code that used the macro.
fn primary(spans: &[RustcSpan]) -> Option<&RustcSpan> {
    let mut span = spans.iter().find(|span| span.is_primary).or(spans.first())?;
    for _ in 0..16 {
        if !span.file_name.starts_with('<') {
            break;
        }
        match &span.expansion {
            Some(expansion) => span = &expansion.span,
            None => break,
        }
    }
    Some(span)
}

fn convert(parser: &mut Parser, diagnostic: RustcDiagnostic) -> Option<Diagnostic> {
    let severity = level_severity(&diagnostic.level)?;
    if is_summary(&diagnostic) {
        return None;
    }
    let code = diagnostic.code.map(|code| code.code);
    let source = match &code {
        Some(code) if code.starts_with("clippy::") => "clippy",
        _ => "rustc",
    };
    let mut related = Vec::new();
    let span = primary(&diagnostic.spans);
    let mut path = None;
    let (mut line, mut col, mut end) = (0, 0, None);
    if let Some(span) = span {
        let file = parser.paths.resolve(&span.file_name);
        line = span.line_start;
        col = span.column_start;
        end = Some((span.line_end, span.column_end));
        if let Some(label) = span.label.as_deref().filter(|label| !label.is_empty()) {
            related.push(Related {
                path: Some(file.clone()),
                line,
                col,
                severity: Severity::Note,
                message: label.to_owned(),
            });
        }
        path = Some(file);
    }
    for other in &diagnostic.spans {
        if other.is_primary {
            continue;
        }
        if let Some(label) = other.label.as_deref().filter(|label| !label.is_empty()) {
            related.push(Related {
                path: Some(parser.paths.resolve(&other.file_name)),
                line: other.line_start,
                col: other.column_start,
                severity: Severity::Note,
                message: label.to_owned(),
            });
        }
    }
    for child in &diagnostic.children {
        let child_severity = level_severity(&child.level).unwrap_or(Severity::Note);
        match primary(&child.spans) {
            Some(span) => related.push(Related {
                path: Some(parser.paths.resolve(&span.file_name)),
                line: span.line_start,
                col: span.column_start,
                severity: child_severity,
                message: child.message.clone(),
            }),
            None => related.push(Related {
                path: None,
                line: 0,
                col: 0,
                severity: child_severity,
                message: child.message.clone(),
            }),
        }
    }
    Some(Diagnostic {
        path,
        line,
        col,
        end,
        severity,
        code,
        message: diagnostic.message,
        source,
        related,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::{
        Severity,
        parse::{Tool, run},
    };

    fn cwd() -> std::path::PathBuf {
        std::env::temp_dir().join("dove-build-tests").join("dove")
    }

    /// Real `cargo build --message-format=json-diagnostic-rendered-ansi`
    /// output (an error with a help child, a clippy-style warning with a
    /// secondary span, the summaries, and the progress messages).
    const OUTPUT: &str = r#"{"reason":"compiler-artifact","package_id":"registry+https://github.com/rust-lang/crates.io-index#serde@1.0.228","manifest_path":"/home/u/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/serde-1.0.228/Cargo.toml","target":{"kind":["lib"],"crate_types":["lib"],"name":"serde","src_path":"/home/u/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/serde-1.0.228/src/lib.rs","edition":"2021","doc":true,"doctest":true,"test":true},"profile":{"opt_level":"0","debuginfo":2,"debug_assertions":true,"overflow_checks":true,"test":false},"features":["default","std"],"filenames":["/home/u/dove/target/debug/deps/libserde-0a1b2c3d.rmeta"],"executable":null,"fresh":true}
{"reason":"compiler-message","package_id":"path+file:///home/u/dove/crates/dove-build#0.1.0","manifest_path":"/home/u/dove/crates/dove-build/Cargo.toml","target":{"kind":["lib"],"crate_types":["lib"],"name":"dove_build","src_path":"/home/u/dove/crates/dove-build/src/lib.rs","edition":"2024","doc":true,"doctest":true,"test":true},"message":{"rendered":"\u001b[0m\u001b[1m\u001b[38;5;9merror[E0425]\u001b[0m\u001b[0m\u001b[1m: cannot find value `x` in this scope\u001b[0m\n\u001b[0m \u001b[0m\u001b[0m\u001b[1m\u001b[38;5;12m--> \u001b[0m\u001b[0mcrates/dove-build/src/lib.rs:3:13\u001b[0m\n\u001b[0m  \u001b[0m\u001b[0m\u001b[1m\u001b[38;5;12m|\u001b[0m\n\u001b[0m\u001b[1m\u001b[38;5;12m3\u001b[0m\u001b[0m \u001b[0m\u001b[0m\u001b[1m\u001b[38;5;12m|\u001b[0m\u001b[0m \u001b[0m\u001b[0m    let z = x;\u001b[0m\n\u001b[0m  \u001b[0m\u001b[0m\u001b[1m\u001b[38;5;12m|\u001b[0m\u001b[0m             \u001b[0m\u001b[0m\u001b[1m\u001b[38;5;9m^\u001b[0m\u001b[0m \u001b[0m\u001b[0m\u001b[1m\u001b[38;5;9mhelp: a local variable with a similar name exists: `y`\u001b[0m\n\n","$message_type":"diagnostic","children":[{"children":[],"code":null,"level":"help","message":"a local variable with a similar name exists","rendered":null,"spans":[{"byte_end":40,"byte_start":39,"column_end":14,"column_start":13,"expansion":null,"file_name":"crates/dove-build/src/lib.rs","is_primary":true,"label":null,"line_end":3,"line_start":3,"suggested_replacement":"y","suggestion_applicability":"MaybeIncorrect","text":[{"highlight_end":14,"highlight_start":13,"text":"    let z = x;"}]}]}],"code":{"code":"E0425","explanation":"An unresolved name was used.\n"},"level":"error","message":"cannot find value `x` in this scope","spans":[{"byte_end":40,"byte_start":39,"column_end":14,"column_start":13,"expansion":null,"file_name":"crates/dove-build/src/lib.rs","is_primary":true,"label":"not found in this scope","line_end":3,"line_start":3,"suggested_replacement":null,"suggestion_applicability":null,"text":[{"highlight_end":14,"highlight_start":13,"text":"    let z = x;"}]}]}}
{"reason":"compiler-message","package_id":"path+file:///home/u/dove/crates/dove-build#0.1.0","manifest_path":"/home/u/dove/crates/dove-build/Cargo.toml","target":{"kind":["lib"],"crate_types":["lib"],"name":"dove_build","src_path":"/home/u/dove/crates/dove-build/src/lib.rs","edition":"2024","doc":true,"doctest":true,"test":true},"message":{"rendered":"\u001b[0m\u001b[1m\u001b[33mwarning\u001b[0m\u001b[0m\u001b[1m: this `if` has identical blocks\u001b[0m\n","$message_type":"diagnostic","children":[{"children":[],"code":null,"level":"note","message":"for further information visit https://rust-lang.github.io/rust-clippy/master/index.html#if_same_then_else","rendered":null,"spans":[]}],"code":{"code":"clippy::if_same_then_else","explanation":null},"level":"warning","message":"this `if` has identical blocks","spans":[{"byte_end":120,"byte_start":100,"column_end":6,"column_start":15,"expansion":null,"file_name":"crates/dove-build/src/run.rs","is_primary":true,"label":null,"line_end":12,"line_start":10,"suggested_replacement":null,"suggestion_applicability":null,"text":[]},{"byte_end":160,"byte_start":130,"column_end":6,"column_start":12,"expansion":null,"file_name":"crates/dove-build/src/run.rs","is_primary":false,"label":"same as this","line_end":14,"line_start":12,"suggested_replacement":null,"suggestion_applicability":null,"text":[]}]}}
{"reason":"compiler-message","package_id":"path+file:///home/u/dove/crates/dove-build#0.1.0","manifest_path":"/home/u/dove/crates/dove-build/Cargo.toml","target":{"kind":["lib"],"crate_types":["lib"],"name":"dove_build","src_path":"/home/u/dove/crates/dove-build/src/lib.rs","edition":"2024","doc":true,"doctest":true,"test":true},"message":{"rendered":"\u001b[0m\u001b[1m\u001b[38;5;9merror\u001b[0m\u001b[0m\u001b[1m: aborting due to 1 previous error\u001b[0m\n\n","$message_type":"diagnostic","children":[],"code":null,"level":"error","message":"aborting due to 1 previous error","spans":[]}}
{"reason":"compiler-message","package_id":"path+file:///home/u/dove/crates/dove-build#0.1.0","manifest_path":"/home/u/dove/crates/dove-build/Cargo.toml","target":{"kind":["lib"],"crate_types":["lib"],"name":"dove_build","src_path":"/home/u/dove/crates/dove-build/src/lib.rs","edition":"2024","doc":true,"doctest":true,"test":true},"message":{"rendered":"\u001b[0m\u001b[1mFor more information about this error, try `rustc --explain E0425`.\u001b[0m\n","$message_type":"diagnostic","children":[],"code":null,"level":"failure-note","message":"For more information about this error, try `rustc --explain E0425`.","spans":[]}}
{"reason":"build-finished","success":false}
running 1 test"#;

    #[test]
    fn cargo_json() {
        let (lines, diagnostics, progress) = run(Tool::Cargo, &cwd(), OUTPUT);
        assert_eq!(progress, vec![(1, None)]);
        assert_eq!(diagnostics.len(), 2);

        let error = &diagnostics[0];
        assert_eq!(error.severity, Severity::Error);
        assert_eq!(error.code.as_deref(), Some("E0425"));
        assert_eq!(error.source, "rustc");
        assert_eq!(error.message, "cannot find value `x` in this scope");
        assert!(
            error
                .path
                .as_deref()
                .is_some_and(|path| path.ends_with(Path::new("crates/dove-build/src/lib.rs")))
        );
        assert_eq!((error.line, error.col, error.end), (3, 13, Some((3, 14))));
        // The primary label, then the help child.
        assert_eq!(error.related.len(), 2);
        assert_eq!(error.related[0].message, "not found in this scope");
        assert_eq!(error.related[1].severity, Severity::Help);

        let warning = &diagnostics[1];
        assert_eq!(warning.source, "clippy");
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!((warning.line, warning.col), (10, 15));
        assert_eq!(warning.related[0].message, "same as this");
        assert_eq!(warning.related[1].path, None);

        // The rendered text goes to the log, in colour; plain lines too.
        assert!(lines[0].contains("error[E0425]"));
        assert!(lines.iter().any(|line| line.contains("aborting due to")));
        assert_eq!(lines.last().map(String::as_str), Some("running 1 test"));
    }

    #[test]
    fn the_progress_bar_gives_the_total_and_leaves_the_log() {
        let output = concat!(
            "\u{1b}[1m\u{1b}[36m    Building\u{1b}[0m [=====>     ] 148/212: dove-git, gpui\n",
            "{\"reason\":\"compiler-artifact\"}\n",
            "   Compiling dove v0.1.0\n",
            "    Building [==========> ] 211/212: dove(bin)\n",
        );
        let (lines, _, progress) = run(Tool::Cargo, &cwd(), output);
        // An artifact after the bar doesn't count over it.
        assert_eq!(progress, vec![(148, Some(212)), (211, Some(212))]);
        assert_eq!(lines, vec!["   Compiling dove v0.1.0"]);
    }

    #[test]
    fn only_cargo_s_bar_is_progress() {
        assert_eq!(super::progress_bar("    Building [ ] 0/3"), Some((0, 3)));
        assert_eq!(super::progress_bar("   Compiling building [x] 1/2"), None);
        assert_eq!(super::progress_bar("    Building [===] waiting"), None);
    }
}
