//! gcc and clang (`file:line:col: error: msg [-Wflag]`), clang-tidy (the
//! same with `[check-name]`), MSVC and tsc (`file(line,col): error C1234:
//! msg`) and CMake (`CMake Warning at file:line (cmd):` and its indented
//! message).

use super::{Raw, split_location};
use crate::Severity;

const GCC_MARKERS: [(&str, Severity); 5] = [
    (": fatal error: ", Severity::Error),
    (": error: ", Severity::Error),
    (": warning: ", Severity::Warning),
    (": note: ", Severity::Note),
    (": remark: ", Severity::Note),
];

/// A gcc, clang or clang-tidy diagnostic line.
pub(super) fn gcc(line: &str) -> Option<Raw<'_>> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let (at, marker, severity) = GCC_MARKERS
        .iter()
        .filter_map(|(marker, severity)| line.find(marker).map(|at| (at, *marker, *severity)))
        .min_by_key(|(at, ..)| *at)?;
    let (file, line_no, col) = split_location(&line[..at])?;
    let (message, code) = split_flag(&line[at + marker.len()..]);
    let source = match &code {
        Some(code) if !code.starts_with('-') => "clang-tidy",
        _ => "build",
    };
    Some(Raw {
        file,
        line: line_no,
        col,
        end: None,
        severity,
        code,
        message: message.to_owned(),
        source,
    })
}

/// The message without its trailing `[-Wflag]` or `[check-name]`, and that
/// flag (`[-Werror,-Wunused-variable]` and `[-Werror=unused-variable]` both
/// give `-Wunused-variable`).
fn split_flag(message: &str) -> (&str, Option<String>) {
    let trimmed = message.trim_end();
    let Some(body) = trimmed.strip_suffix(']') else {
        return (trimmed, None);
    };
    let Some(open) = body.rfind(" [") else {
        return (trimmed, None);
    };
    let flag = &body[open + 2..];
    let flag_like = flag.contains('-')
        && !flag.starts_with('[')
        && flag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'=' | b',' | b'.' | b'+'));
    if !flag_like {
        return (trimmed, None);
    }
    let flag = flag.rsplit(',').next().unwrap_or(flag);
    let flag = match flag.strip_prefix("-Werror=") {
        Some(name) => format!("-W{name}"),
        None => flag.to_owned(),
    };
    (body[..open].trim_end(), Some(flag))
}

const MSVC_SEVERITIES: [(&str, Severity); 6] = [
    ("fatal error", Severity::Error),
    ("command line error", Severity::Error),
    ("command line warning", Severity::Warning),
    ("error", Severity::Error),
    ("warning", Severity::Warning),
    ("note", Severity::Note),
];

/// An MSVC, clang-cl, tsc or C# diagnostic line: `file(line[,col[,eline,ecol]]):
/// error CODE: msg`, or a tool's own `LINK : fatal error LNK1104: msg`.
/// `source` names the tool for file diagnostics (tsc codes say `tsc`
/// regardless).
pub(super) fn msvc<'a>(line: &'a str, source: &'static str) -> Option<Raw<'a>> {
    let line = line.trim_start();
    let (file, numbers, rest) = match located(line) {
        Some(found) => found,
        None => {
            // `LINK : fatal error …`, `cl : command line warning …`,
            // `main.obj : error LNK2019: …`: no file to open.
            let at = line.find(" : ")?;
            let tool = &line[..at];
            if tool.is_empty() || tool.contains(char::is_whitespace) {
                return None;
            }
            (None, [0; 4], &line[at + 3..])
        }
    };
    let (severity, rest) = MSVC_SEVERITIES
        .iter()
        .find_map(|(word, severity)| rest.strip_prefix(word).map(|rest| (*severity, rest)))?;
    let (code, message) = if let Some(message) = rest.strip_prefix(": ") {
        (None, message)
    } else {
        let rest = rest.strip_prefix(' ')?;
        let (code, message) = rest.split_once(": ")?;
        let code_like = code.starts_with(|c: char| c.is_ascii_alphabetic())
            && code.bytes().all(|b| b.is_ascii_alphanumeric());
        if !code_like {
            return None;
        }
        (Some(code.to_owned()), message)
    };
    // A tool's own message needs its code, so that prose with " : " in it
    // is not taken for one.
    if file.is_none() && code.is_none() {
        return None;
    }
    let source = match &code {
        Some(code) if code.starts_with("TS") => "tsc",
        _ => source,
    };
    let [line_no, col, end_line, end_col] = numbers;
    Some(Raw {
        file,
        line: line_no,
        col,
        end: (end_line > 0).then_some((end_line, end_col)),
        severity,
        code,
        message: strip_project(message).to_owned(),
        source,
    })
}

/// `file(12)`, `file(12,5)` or `file(12,5,12,9)` followed by `: `, and what
/// comes after.
fn located(line: &str) -> Option<(Option<&str>, [u32; 4], &str)> {
    let close = line.find("): ")?;
    let open = line[..close].rfind('(')?;
    let file = &line[..open];
    if file.is_empty() {
        return None;
    }
    let mut numbers = [0u32; 4];
    let mut count = 0;
    for part in line[open + 1..close].split(',') {
        if count == 4 {
            return None;
        }
        numbers[count] = part.trim().parse().ok()?;
        count += 1;
    }
    if count == 3 {
        return None;
    }
    Some((Some(file), numbers, &line[close + 3..]))
}

/// The message without MSBuild's trailing ` [C:\…\project.vcxproj]`.
fn strip_project(message: &str) -> &str {
    let trimmed = message.trim_end();
    if let Some(body) = trimmed.strip_suffix(']')
        && let Some(open) = body.rfind(" [")
        && body[open + 2..].ends_with("proj")
    {
        return body[..open].trim_end();
    }
    trimmed
}

pub(super) enum CMakeHeader {
    /// `CMake Warning at file:12 (message):`, its message on the lines below.
    Block(CMakeBlock),
    /// `CMake Error: message` on one line.
    Inline(Raw<'static>),
}

/// A CMake message being collected.
pub(super) struct CMakeBlock {
    file: Option<String>,
    line: u32,
    severity: Severity,
    message: String,
}

pub(super) enum Feed {
    /// The line was part of the message.
    Taken,
    /// The message is over; `consumed` when the line was its end (a blank
    /// line), not something else to read.
    Done { consumed: bool },
}

/// A CMake message header: `CMake Error at CMakeLists.txt:4 (find_package):`,
/// `CMake Warning (dev) in src/CMakeLists.txt:`, `CMake Deprecation Warning
/// at …`, or `CMake Error: The source directory "…" does not exist.`
pub(super) fn cmake_header(line: &str) -> Option<CMakeHeader> {
    let rest = line.strip_prefix("CMake ")?;
    let (severity, rest) = [
        ("Error", Severity::Error),
        ("Warning", Severity::Warning),
        ("Deprecation Warning", Severity::Warning),
        ("Deprecation Error", Severity::Error),
    ]
    .into_iter()
    .find_map(|(word, severity)| rest.strip_prefix(word).map(|rest| (severity, rest)))?;
    let rest = rest.strip_prefix(" (dev)").unwrap_or(rest);
    if let Some(message) = rest.strip_prefix(": ") {
        return Some(CMakeHeader::Inline(Raw {
            file: None,
            line: 0,
            col: 0,
            end: None,
            severity,
            code: None,
            message: message.trim().to_owned(),
            source: "cmake",
        }));
    }
    let location = rest
        .strip_prefix(" at ")
        .or_else(|| rest.strip_prefix(" in "))?
        .strip_suffix(':')?;
    // `file:line (command)`, or just `file`.
    let location = match location.rfind(" (") {
        Some(open) if location.ends_with(')') => &location[..open],
        _ => location,
    };
    let (file, line_no) = match location.rsplit_once(':') {
        Some((file, line_no)) if line_no.parse::<u32>().is_ok() => (file, line_no.parse().unwrap_or(0)),
        _ => (location, 0),
    };
    Some(CMakeHeader::Block(CMakeBlock {
        file: (!file.is_empty()).then(|| file.to_owned()),
        line: line_no,
        severity,
        message: String::new(),
    }))
}

impl CMakeBlock {
    pub(super) fn feed(&mut self, line: &str) -> Feed {
        if line.trim().is_empty() {
            return if self.message.is_empty() {
                Feed::Taken
            } else {
                Feed::Done { consumed: true }
            };
        }
        if !line.starts_with(' ') {
            return Feed::Done { consumed: false };
        }
        if !self.message.is_empty() {
            self.message.push(' ');
        }
        self.message.push_str(line.trim());
        Feed::Taken
    }

    /// The file (as CMake named it) and the diagnostic, when it said anything.
    pub(super) fn finish(self) -> Option<(Option<String>, Raw<'static>)> {
        if self.message.is_empty() {
            return None;
        }
        Some((
            self.file,
            Raw {
                file: None,
                line: self.line,
                col: 0,
                end: None,
                severity: self.severity,
                code: None,
                message: self.message,
                source: "cmake",
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::parse::{Tool, run};

    fn cwd() -> PathBuf {
        std::env::temp_dir().join("dove-build-tests").join("kestrel")
    }

    fn ends_with(path: &Option<PathBuf>, tail: &str) -> bool {
        path.as_deref().is_some_and(|path| path.ends_with(Path::new(tail)))
    }

    #[test]
    fn gcc_error_with_notes_and_excerpts() {
        let output = "\
[141/388] Building CXX object src/render/CMakeFiles/render.dir/queue.cpp.o
FAILED: src/render/CMakeFiles/render.dir/queue.cpp.o
/usr/bin/g++ -I../src -g -std=c++20 -o src/render/CMakeFiles/render.dir/queue.cpp.o -c ../src/render/queue.cpp
../src/render/queue.cpp: In member function 'void kestrel::render::Queue::submit(std::span<const kestrel::render::CommandBuffer>)':
../src/render/queue.cpp:13:9: error: no matching function for call to 'kestrel::render::Queue::flush(std::scoped_lock<std::mutex>&)'
   13 |         flush(lock);
      |         ~~~~~^~~~~~
In file included from ../src/render/queue.cpp:1:
../src/render/queue.hpp:20:10: note: candidate: 'void kestrel::render::Queue::flush_locked()'
   20 |     void flush_locked();
      |          ^~~~~~~~~~~~
../src/render/device.cpp:141:12: warning: unused variable 'fence' [-Wunused-variable]
  141 |     VkFence fence = VK_NULL_HANDLE;
      |             ^~~~~
ninja: build stopped: subcommand failed.";
        let (lines, diagnostics, progress) = run(Tool::CFamily, &cwd().join("build"), output);
        assert_eq!(lines.len(), output.lines().count());
        assert_eq!(progress, vec![(141, Some(388))]);
        assert_eq!(diagnostics.len(), 2);

        let error = &diagnostics[0];
        assert_eq!(error.severity, Severity::Error);
        assert!(ends_with(&error.path, "src/render/queue.cpp"));
        assert_eq!((error.line, error.col), (13, 9));
        assert_eq!(
            error.message,
            "no matching function for call to 'kestrel::render::Queue::flush(std::scoped_lock<std::mutex>&)'"
        );
        assert_eq!(error.source, "build");
        assert_eq!(error.related.len(), 1);
        assert_eq!(error.related[0].severity, Severity::Note);
        assert_eq!(error.related[0].line, 20);
        assert!(error.related[0].message.starts_with("candidate: "));

        let warning = &diagnostics[1];
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!((warning.line, warning.col), (141, 12));
        assert_eq!(warning.code.as_deref(), Some("-Wunused-variable"));
        assert_eq!(warning.message, "unused variable 'fence'");
    }

    #[test]
    fn clang_and_clang_tidy() {
        let output = "\
/home/u/kestrel/src/render/queue.cpp:13:9: error: no matching member function for call to 'flush'
        flush(lock);
        ^~~~~
/home/u/kestrel/src/render/queue.hpp:20:10: note: candidate function not viable: requires 0 arguments, but 1 was provided
    void flush_locked();
         ^
/home/u/kestrel/src/render/queue.cpp:18:5: warning: ignoring return value of function declared with 'nodiscard' attribute [-Werror,-Wunused-result]
    device_.submit(pending_);
    ^~~~~~~~~~~~~~ ~~~~~~~~
/home/u/kestrel/src/render/device.cpp:141:12: warning: Value stored to 'fence' during its initialization is never read [clang-analyzer-deadcode.DeadStores]
clang: error: linker command failed with exit code 1 (use -v to see invocation)
1 warning and 1 error generated.";
        let (_, diagnostics, _) = run(Tool::CFamily, &cwd(), output);
        assert_eq!(diagnostics.len(), 4);
        assert_eq!(diagnostics[0].related.len(), 1);
        assert_eq!(diagnostics[1].code.as_deref(), Some("-Wunused-result"));
        assert_eq!(
            diagnostics[1].message,
            "ignoring return value of function declared with 'nodiscard' attribute"
        );
        assert_eq!(diagnostics[2].source, "clang-tidy");
        assert_eq!(diagnostics[2].code.as_deref(), Some("clang-analyzer-deadcode.DeadStores"));
        assert_eq!(diagnostics[3].path, None);
        assert_eq!(diagnostics[3].severity, Severity::Error);
        assert!(diagnostics[3].message.starts_with("linker command failed"));
    }

    #[test]
    fn gcc_windows_paths_and_werror() {
        let raw = gcc(r"C:\kestrel\src\render\queue.cpp:13:9: error: unused variable 'x' [-Werror=unused-variable]")
            .expect("a diagnostic");
        assert_eq!(raw.file, Some(r"C:\kestrel\src\render\queue.cpp"));
        assert_eq!((raw.line, raw.col), (13, 9));
        assert_eq!(raw.code.as_deref(), Some("-Wunused-variable"));
        // Brackets in the message are not a flag.
        let raw = gcc("a.cpp:3:1: warning: 'f' declared [[nodiscard]]").expect("a diagnostic");
        assert_eq!(raw.message, "'f' declared [[nodiscard]]");
        assert_eq!(raw.code, None);
        assert!(gcc("Building CXX object src/render/CMakeFiles/render.dir/queue.cpp.o").is_none());
    }

    #[test]
    fn msvc_output() {
        let output = r"
  queue.cpp
C:\kestrel\src\render\queue.cpp(13,9): error C2039: 'flush': is not a member of 'kestrel::render::Queue' [C:\kestrel\build\src\render\render.vcxproj]
C:\kestrel\src\render\queue.hpp(8): note: see declaration of 'kestrel::render::Queue' [C:\kestrel\build\src\render\render.vcxproj]
C:\Program Files (x86)\Windows Kits\10\Include\um\winnt.h(12,1): warning C4005: 'MAX': macro redefinition
cl : command line warning D9002: ignoring unknown option '-Wall'
LINK : fatal error LNK1104: cannot open file 'vulkan-1.lib' [C:\kestrel\build\kestrel.vcxproj]";
        let (_, diagnostics, _) = run(Tool::CFamily, &cwd(), output);
        assert_eq!(diagnostics.len(), 4);
        let error = &diagnostics[0];
        assert_eq!(error.code.as_deref(), Some("C2039"));
        assert_eq!((error.line, error.col), (13, 9));
        assert_eq!(error.message, "'flush': is not a member of 'kestrel::render::Queue'");
        assert_eq!(error.related.len(), 1);
        assert_eq!(error.related[0].line, 8);
        assert_eq!(diagnostics[1].severity, Severity::Warning);
        assert!(
            diagnostics[1]
                .path
                .as_deref()
                .is_some_and(|path| path.to_string_lossy().contains("Windows Kits"))
        );
        assert_eq!(diagnostics[2].code.as_deref(), Some("D9002"));
        assert_eq!(diagnostics[2].path, None);
        assert_eq!(diagnostics[3].code.as_deref(), Some("LNK1104"));
        assert_eq!(diagnostics[3].message, "cannot open file 'vulkan-1.lib'");
    }

    #[test]
    fn msvc_ranges_and_clang_cl() {
        let raw = msvc(r"src\a.cpp(3,5,3,9): error: use of undeclared identifier 'x'", "build").expect("a diagnostic");
        assert_eq!((raw.line, raw.col, raw.end), (3, 5, Some((3, 9))));
        assert_eq!(raw.code, None);
        assert!(msvc("Note : this is prose", "build").is_none());
    }

    #[test]
    fn cmake_messages() {
        let output = "\
-- The CXX compiler identification is Clang 19.1.0
CMake Warning at src/render/CMakeLists.txt:12 (message):
  Vulkan SDK not found, linking the stub loader


CMake Error at CMakeLists.txt:4 (find_package):
  By not providing \"FindGlfw.cmake\" in CMAKE_MODULE_PATH this project has
  asked CMake to find a package configuration file provided by \"Glfw\".
Call Stack (most recent call first):
  CMakeLists.txt:20 (include)

CMake Error: The source directory \"/nowhere\" does not exist.
-- Configuring incomplete, errors occurred!";
        let (_, diagnostics, _) = run(Tool::CFamily, &cwd(), output);
        assert_eq!(diagnostics.len(), 3);
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        assert_eq!(diagnostics[0].line, 12);
        assert_eq!(diagnostics[0].source, "cmake");
        assert!(ends_with(&diagnostics[0].path, "src/render/CMakeLists.txt"));
        assert_eq!(diagnostics[0].message, "Vulkan SDK not found, linking the stub loader");
        assert_eq!(diagnostics[1].severity, Severity::Error);
        assert_eq!(diagnostics[1].line, 4);
        assert!(diagnostics[1].message.starts_with("By not providing \"FindGlfw.cmake\" in CMAKE_MODULE_PATH this project has asked"));
        assert_eq!(diagnostics[2].path, None);
        assert_eq!(diagnostics[2].message, "The source directory \"/nowhere\" does not exist.");
    }
}
