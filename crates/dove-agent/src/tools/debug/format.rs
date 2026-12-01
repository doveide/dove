//! How the `debug` tool writes what it reads: frames as `#n name at
//! file:line`, source excerpts with the current line marked, variables as
//! an indented tree with the references that expand them.

use std::path::Path;

use dove_dap::protocol::{StackFrame, Variable};

use super::super::util;

/// Longest value shown on a row (longer ones end with `…`).
pub const MAX_VALUE: usize = 240;

/// Where `frame` is: `main.cpp:12` (relative to `cwd`), the module for code
/// without a source (`ntdll.dll (disassembly)`), or `no source`.
pub fn frame_place(frame: &StackFrame, cwd: &Path) -> String {
    let Some(source) = frame.source.as_ref() else { return "no source".to_owned() };
    if let Some(path) = source.file(Path::is_file) {
        return format!("{}:{}", util::display_path(cwd, path), frame.line);
    }
    if let Some(module) = source.module() {
        return format!("{module} (disassembly)");
    }
    match (&source.path, &source.name) {
        (Some(path), _) if !path.is_empty() => format!("{path}:{} (not on this computer)", frame.line),
        (_, Some(name)) if source.has_reference() => format!("{name}:{}", frame.line),
        _ => "no source".to_owned(),
    }
}

/// `#0 process(int*) at main.cpp:12`, `>` marking the frame the report is
/// about.
pub fn frame_row(ix: usize, frame: &StackFrame, cwd: &Path, current: bool) -> String {
    let mark = if current { ">" } else { " " };
    format!("{mark}#{ix} {} at {}", frame.name, frame_place(frame, cwd))
}

/// The frame a stop is about: the first with a source file among the top
/// three (not inside a runtime without sources), unless a step stopped
/// where it went.
pub fn focus_frame(frames: &[StackFrame], reason: &str) -> usize {
    if reason == "step" {
        return 0;
    }
    frames
        .iter()
        .take(3)
        .position(|frame| frame.source.as_ref().is_some_and(|source| source.file(Path::is_file).is_some()))
        .unwrap_or(0)
}

/// Whether `frame`'s code is its disassembly (a step there is one
/// instruction).
pub fn is_disassembly(frame: &StackFrame) -> bool {
    frame.source.as_ref().is_some_and(|source| source.module().is_some())
}

/// The lines of `text` around 1-based `line`, numbered, `>` on `line`.
pub fn excerpt(text: &str, line: u32, context: u32) -> String {
    let line = line.max(1);
    let first = line.saturating_sub(context).max(1);
    let last = line + context;
    let width = last.to_string().len();
    let mut out = String::new();
    for (n, text) in text.lines().enumerate() {
        let n = n as u32 + 1;
        if n < first {
            continue;
        }
        if n > last {
            break;
        }
        let mark = if n == line { ">" } else { " " };
        let (text, _) = util::truncate_chars(text.trim_end(), 200);
        out.push_str(&format!("{mark}{n:>width$} | {text}\n"));
    }
    out
}

/// `name: type = value` (`{ref N}` when it has children not shown).
pub fn variable_row(variable: &Variable, depth: usize, expanded: bool) -> String {
    let indent = "  ".repeat(depth + 1);
    let value = one_line(&variable.value);
    let mut row = match variable.type_.as_deref().filter(|kind| !kind.is_empty()) {
        Some(kind) => format!("{indent}{}: {kind} = {value}", variable.name),
        None => format!("{indent}{} = {value}", variable.name),
    };
    if variable.variables_reference > 0 && !expanded {
        row.push_str(&format!(" {{ref {}}}", variable.variables_reference));
    }
    row
}

/// A value on one line, cut at [`MAX_VALUE`].
pub fn one_line(value: &str) -> String {
    let joined: String = if value.contains('\n') {
        value.lines().map(str::trim).collect::<Vec<_>>().join(" ")
    } else {
        value.to_owned()
    };
    let (cut, truncated) = util::truncate_chars(&joined, MAX_VALUE);
    if truncated { format!("{cut}…") } else { cut.into_owned() }
}

/// Whether `line` is the adapter talking about itself rather than the
/// program: lldb-dap's banner and setup echo (it sends the program's own
/// output on the same `console` channel).
pub fn is_chatter(line: &str) -> bool {
    line.starts_with("To get started with the debug console")
        || line.starts_with("For more information visit https://lldb.llvm.org")
        || (line.starts_with("Running ") && line.ends_with("Commands:"))
        || line.starts_with("(lldb) ")
        || line.starts_with("Executable binary set to ")
        || line.starts_with("Attached to process ")
}

/// The last `max` of `lines`, saying how many came before.
pub fn tail(lines: &[String], max: usize) -> String {
    let mut out = String::new();
    if lines.len() > max {
        out.push_str(&format!("[… {} earlier lines; `output` reads them]\n", lines.len() - max));
    }
    for line in &lines[lines.len().saturating_sub(max)..] {
        let (line, _) = util::truncate_chars(line, 400);
        out.push_str(&line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use dove_dap::protocol::parse_body;
    use serde_json::json;

    use super::*;

    fn frame(value: serde_json::Value) -> StackFrame {
        parse_body(&value)
    }

    #[test]
    fn excerpts_mark_the_line_and_stay_in_the_file() {
        let text = "a\nb\nc\nd\ne\nf\n";
        assert_eq!(excerpt(text, 2, 2), " 1 | a\n>2 | b\n 3 | c\n 4 | d\n");
        assert_eq!(excerpt(text, 6, 1), " 5 | e\n>6 | f\n");
    }

    #[test]
    fn frames_say_their_file_module_or_nothing() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = frame(json!({"id": 1, "name": "main", "line": 3, "source": {"path": manifest}}));
        assert_eq!(frame_row(0, &file, cwd, true), ">#0 main at Cargo.toml:3");
        let dll = frame(json!({"id": 2, "name": "RtlUserThreadStart", "line": 4,
            "source": {"path": "C:\\Windows\\System32\\ntdll.dll`RtlUserThreadStart", "sourceReference": 7}}));
        assert_eq!(frame_place(&dll, cwd), "ntdll.dll (disassembly)");
        assert!(is_disassembly(&dll));
        assert_eq!(frame_place(&frame(json!({"id": 3, "name": "x"})), cwd), "no source");
        // A runtime's frames first: the report is about the user's code.
        assert_eq!(focus_frame(&[dll.clone(), file.clone()], "exception"), 1);
        assert_eq!(focus_frame(&[dll, file], "step"), 0);
    }

    #[test]
    fn variables_show_type_value_and_reference() {
        let variable: Variable = parse_body(&json!({"name": "p", "value": "0x0000000000000000", "type": "int *", "variablesReference": 5}));
        assert_eq!(variable_row(&variable, 0, false), "  p: int * = 0x0000000000000000 {ref 5}");
        assert_eq!(variable_row(&variable, 1, true), "    p: int * = 0x0000000000000000");
        let long = "x".repeat(MAX_VALUE + 10);
        assert!(one_line(&long).ends_with('…'));
        assert_eq!(one_line("{\n  a = 1\n  b = 2\n}"), "{ a = 1 b = 2 }");
    }

    #[test]
    fn lldb_talking_about_itself_is_told_apart() {
        for line in [
            "To get started with the debug console try \"<variable>\", \"<lldb-cmd>\" or \"help [<lldb-cmd>]\"",
            "Running initCommands:",
            "(lldb) settings set stop-disassembly-display no-source",
            "Executable binary set to 'C:\\x\\crash.exe' (x86_64-pc-windows-gnu).",
            "Attached to process 64476.",
        ] {
            assert!(is_chatter(line), "{line}");
        }
        assert!(!is_chatter("summing 4 nodes"));
        assert!(!is_chatter("Running tests"));
    }

    #[test]
    fn tails_say_what_they_left_out() {
        let lines: Vec<String> = (1..=5).map(|n| n.to_string()).collect();
        assert_eq!(tail(&lines, 2), "[… 3 earlier lines; `output` reads them]\n4\n5\n");
        assert_eq!(tail(&lines[..1], 2), "1\n");
    }
}
