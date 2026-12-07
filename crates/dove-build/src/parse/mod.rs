//! Diagnostics out of build output, a line at a time.
//!
//! A [`Parser`] knows which tool family is talking ([`Tool`]) and turns each
//! output line into [`BuildEvent`]s: the line itself for the log (cargo's
//! JSON becomes the rendered text it carries), the diagnostics in it, and
//! progress. gcc, clang and MSVC follow an error with its notes, so a C
//! diagnostic is held until the next one starts (or the block ends) to
//! collect them.

mod c;
mod cargo;
mod go;
mod node;

pub use cargo::progress_bar as cargo_progress_bar;

use std::path::{Path, PathBuf};

use crate::{BuildEvent, Diagnostic, Related, Severity, ansi, paths::Resolver};

/// The family of tool whose output a [`Parser`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// cargo with `--message-format=json-diagnostic-rendered-ansi`.
    Cargo,
    /// CMake, ninja and make driving gcc, clang, clang-tidy or MSVC.
    CFamily,
    /// `go build`.
    Go,
    /// `go vet`: its findings are warnings.
    GoVet,
    /// `go test -json`.
    GoTest,
    /// npm, pnpm, yarn or bun scripts: tsc and eslint.
    Node,
}

/// A diagnostic as a tool printed it, before its file is resolved.
#[derive(Debug)]
pub(crate) struct Raw<'a> {
    pub file: Option<&'a str>,
    pub line: u32,
    pub col: u32,
    pub end: Option<(u32, u32)>,
    pub severity: Severity,
    pub code: Option<String>,
    pub message: String,
    pub source: &'static str,
}

pub struct Parser {
    tool: Tool,
    paths: Resolver,
    /// A C diagnostic still collecting its notes.
    pending: Option<Diagnostic>,
    /// A `CMake Error at …` block still collecting its message.
    cmake: Option<c::CMakeBlock>,
    /// The file eslint's stylish output is listing problems for.
    eslint_file: Option<PathBuf>,
    go_test: go::TestState,
    /// Crates cargo finished, for its progress.
    artifacts: u32,
    /// How many crates cargo builds in all, once its progress bar said.
    cargo_total: Option<u32>,
}

impl Parser {
    /// A parser for `tool` running in `cwd` (where relative file names in
    /// its output start).
    pub fn new(tool: Tool, cwd: &Path) -> Self {
        let base = match tool {
            // rustc names files relative to the workspace root.
            Tool::Cargo => cargo::workspace_root(cwd),
            _ => cwd.to_path_buf(),
        };
        Self {
            tool,
            paths: Resolver::new(&base),
            pending: None,
            cmake: None,
            eslint_file: None,
            go_test: if tool == Tool::GoTest {
                go::TestState::new(cwd)
            } else {
                go::TestState::default()
            },
            artifacts: 0,
            cargo_total: None,
        }
    }

    /// Read one line of output (without its line ending).
    pub fn line(&mut self, line: &str, out: &mut Vec<BuildEvent>) {
        let structured = line.starts_with('{')
            && match self.tool {
                Tool::Cargo => cargo::message(self, line, out),
                Tool::GoTest => go::test_event(self, line, out),
                _ => false,
            };
        if structured {
            return;
        }
        if self.tool == Tool::Cargo
            && let Some((done, total)) = cargo::progress_bar(&ansi::strip(line))
        {
            self.cargo_total = Some(total);
            out.push(BuildEvent::Progress { done, total: Some(total) });
            return;
        }
        out.push(BuildEvent::Line(line.to_owned()));
        let plain = ansi::strip(line);
        self.text(&plain, out);
    }

    /// The output ended: let go of whatever is still being collected.
    pub fn finish(&mut self, out: &mut Vec<BuildEvent>) {
        if let Some(block) = self.cmake.take() {
            self.emit_cmake(block, out);
        }
        self.flush(out);
        self.eslint_file = None;
    }

    /// The diagnostics and progress in one line of plain text.
    fn text(&mut self, line: &str, out: &mut Vec<BuildEvent>) {
        match self.tool {
            Tool::Cargo => {}
            Tool::CFamily => self.c_family(line, out),
            Tool::Go | Tool::GoVet | Tool::GoTest => {
                if let Some(raw) = go::parse(line, self.tool) {
                    let diagnostic = self.resolve(raw, None);
                    out.push(BuildEvent::Diagnostic(diagnostic));
                }
            }
            Tool::Node => self.node(line, out),
        }
    }

    fn c_family(&mut self, line: &str, out: &mut Vec<BuildEvent>) {
        if let Some(progress) = progress(line) {
            out.push(progress);
        }
        if let Some(block) = self.cmake.as_mut() {
            match block.feed(line) {
                c::Feed::Taken => return,
                c::Feed::Done { consumed } => {
                    let block = self.cmake.take().expect("checked above");
                    self.emit_cmake(block, out);
                    if consumed {
                        return;
                    }
                }
            }
        }
        match c::cmake_header(line) {
            Some(c::CMakeHeader::Block(block)) => {
                self.flush(out);
                self.cmake = Some(block);
                return;
            }
            Some(c::CMakeHeader::Inline(raw)) => {
                self.flush(out);
                let diagnostic = self.resolve(raw, None);
                out.push(BuildEvent::Diagnostic(diagnostic));
                return;
            }
            None => {}
        }
        if let Some(raw) = c::gcc(line).or_else(|| c::msvc(line, "build")) {
            self.offer(raw, out);
        } else if !continues_block(line) {
            // Not a source excerpt, caret or include trace: the diagnostic's
            // block is over.
            self.flush(out);
        }
    }

    fn node(&mut self, line: &str, out: &mut Vec<BuildEvent>) {
        if let Some(raw) = c::msvc(line, "tsc") {
            self.offer(raw, out);
            return;
        }
        if let Some(file) = node::eslint_file(line) {
            self.flush(out);
            self.eslint_file = Some(crate::paths::canonical(Path::new(file)));
            return;
        }
        if let Some(file) = &self.eslint_file {
            if let Some(mut diagnostic) = node::eslint_problem(line) {
                diagnostic.path = Some(file.clone());
                out.push(BuildEvent::Diagnostic(diagnostic));
                return;
            }
            if !line.starts_with(char::is_whitespace) {
                self.eslint_file = None;
            }
        }
        if let Some(raw) = c::gcc(line) {
            self.offer(raw, out);
        } else if !continues_block(line) {
            self.flush(out);
        }
    }

    /// A C diagnostic: notes join the one before; anything else starts a
    /// new one.
    fn offer(&mut self, raw: Raw<'_>, out: &mut Vec<BuildEvent>) {
        let diagnostic = self.resolve(raw, None);
        if matches!(diagnostic.severity, Severity::Note | Severity::Help)
            && let Some(pending) = self.pending.as_mut()
        {
            pending.related.push(Related {
                path: diagnostic.path,
                line: diagnostic.line,
                col: diagnostic.col,
                severity: diagnostic.severity,
                message: diagnostic.message,
            });
            return;
        }
        self.flush(out);
        self.pending = Some(diagnostic);
    }

    fn flush(&mut self, out: &mut Vec<BuildEvent>) {
        if let Some(diagnostic) = self.pending.take() {
            out.push(BuildEvent::Diagnostic(diagnostic));
        }
    }

    fn emit_cmake(&mut self, block: c::CMakeBlock, out: &mut Vec<BuildEvent>) {
        if let Some((file, raw)) = block.finish() {
            let mut diagnostic = self.resolve(raw, None);
            if let Some(file) = file {
                diagnostic.path = Some(self.paths.resolve(&file));
            }
            out.push(BuildEvent::Diagnostic(diagnostic));
        }
    }

    /// `raw` with its file resolved against `base` (the tool's folder when
    /// `None`).
    fn resolve(&mut self, raw: Raw<'_>, base: Option<&Path>) -> Diagnostic {
        let path = raw.file.map(|file| match base {
            Some(base) => crate::paths::resolve_in(base, file),
            None => self.paths.resolve(file),
        });
        Diagnostic {
            path,
            line: raw.line,
            col: raw.col,
            end: raw.end,
            severity: raw.severity,
            code: raw.code,
            message: raw.message,
            source: raw.source,
            related: Vec::new(),
        }
    }
}

/// Ninja's `[142/388] …` or a CMake makefile's `[ 42%] …`.
fn progress(line: &str) -> Option<BuildEvent> {
    let inner = line.strip_prefix('[')?;
    let close = inner.find(']')?;
    let inner = &inner[..close];
    if let Some(percent) = inner.strip_suffix('%') {
        let done = percent.trim().parse().ok()?;
        return Some(BuildEvent::Progress {
            done,
            total: Some(100),
        });
    }
    let (done, total) = inner.split_once('/')?;
    Some(BuildEvent::Progress {
        done: done.trim().parse().ok()?,
        total: Some(total.trim().parse().ok()?),
    })
}

/// `file:line:col`, `file:line` or (for a program's own messages, such as
/// `clang: error: …`) a bare program name.
fn split_location(location: &str) -> Option<(Option<&str>, u32, u32)> {
    if let Some((rest, last)) = location.rsplit_once(':')
        && let Ok(last) = last.parse::<u32>()
    {
        if let Some((file, line)) = rest.rsplit_once(':')
            && let Ok(line) = line.parse::<u32>()
            && !file.is_empty()
        {
            return Some((Some(file), line, last));
        }
        return (!rest.is_empty()).then_some((Some(rest), last, 0));
    }
    // A program name: no spaces, so prose that happens to contain
    // ": error: " is not taken for a diagnostic, and no parentheses, so an
    // MSVC location (`file(12): note: …`) is left to the MSVC parser.
    let program = !location.is_empty() && !location.contains(|c: char| c.is_whitespace() || c == '(' || c == ')');
    program.then_some((None, 0, 0))
}

/// Whether a line that is not a diagnostic still belongs to the C
/// diagnostics around it: an include trace (`In file included from …`), a
/// function context (`a.cpp: In member function …`) or a template
/// backtrace (`a.cpp:10:5:   required from here`). Anything else that is not
/// indented ends the block.
fn continues_block(line: &str) -> bool {
    line.starts_with(char::is_whitespace)
        || line.is_empty()
        || line.starts_with("In file included from ")
        || line.contains(": In ")
        || line.contains(":   ")
}

#[cfg(test)]
pub(crate) fn run(tool: Tool, cwd: &Path, output: &str) -> (Vec<String>, Vec<Diagnostic>, Vec<(u32, Option<u32>)>) {
    let mut parser = Parser::new(tool, cwd);
    let mut events = Vec::new();
    for line in output.lines() {
        parser.line(line, &mut events);
    }
    parser.finish(&mut events);
    let mut lines = Vec::new();
    let mut diagnostics = Vec::new();
    let mut progress = Vec::new();
    for event in events {
        match event {
            BuildEvent::Line(line) => lines.push(line),
            BuildEvent::Diagnostic(diagnostic) => diagnostics.push(diagnostic),
            BuildEvent::Progress { done, total } => progress.push((done, total)),
            _ => {}
        }
    }
    (lines, diagnostics, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations() {
        assert_eq!(split_location("src/a.cpp:13:9"), Some((Some("src/a.cpp"), 13, 9)));
        assert_eq!(split_location(r"C:\src\a.cpp:13:9"), Some((Some(r"C:\src\a.cpp"), 13, 9)));
        assert_eq!(split_location(r"C:\src\a.cpp:13"), Some((Some(r"C:\src\a.cpp"), 13, 0)));
        assert_eq!(split_location("clang"), Some((None, 0, 0)));
        assert_eq!(split_location("some prose"), None);
    }

    #[test]
    fn ninja_and_make_progress() {
        assert!(matches!(
            progress("[142/388] Building CXX object src/core/CMakeFiles/core.dir/arena.cpp.o"),
            Some(BuildEvent::Progress {
                done: 142,
                total: Some(388)
            })
        ));
        assert!(matches!(
            progress("[ 42%] Building CXX object src/CMakeFiles/core.dir/arena.cpp.o"),
            Some(BuildEvent::Progress {
                done: 42,
                total: Some(100)
            })
        ));
        assert!(progress("[[nodiscard]] int f();").is_none());
    }
}
