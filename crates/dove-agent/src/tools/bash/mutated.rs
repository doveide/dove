//! Static analysis of files a `bash` command mutates, for Live Share's
//! `team_overlap` guard.
//!
//! Uses the same tree-sitter-bash parser as [`super::critical`] so quoted
//! prose (`echo "rm src/api.rs"`) and read-only commands (`sed 's/a/b/' f`,
//! `cat f`, `cargo test`) never trigger false overlaps, while in-place edits
//! (`sed -i`, `perl -i`), deletions (`rm`, `git rm`), moves (`mv`, `git mv`),
//! copies (`cp`, `install`), writers (`tee`, `dd of=`, `truncate`), output
//! redirections (`>`, `>>`, `>|`, `&>`), patches (`git apply`, `patch`),
//! formatters (`rustfmt`, `prettier -w`, `gofmt -w`, …), and nested shells
//! (`bash -c`, `sh -c`) report every mutated path.

use std::path::{Path, PathBuf};

use dove_llm::Json;
use tree_sitter::Node;

use super::{
    cd,
    critical::{command_start, is_short_cluster, parse, program, shell_script, value},
    shell::{ShellKind, shell},
};
use crate::tools::{Scratch, ToolCx, util};

/// How deep nested `bash -c` / `sh -c` scripts are inspected.
const MAX_DEPTH: usize = 4;

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "fish", "cmd", "powershell", "pwsh"];

/// Whether a command deletes/moves-away a path or writes/modifies it in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MutationKind {
    Write,
    Delete,
}

/// One path mutated by a `bash` call (resolved against the command's working
/// directory; may name a concrete file, an existing directory, or a glob).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MutatedPath {
    pub path: PathBuf,
    pub kind: MutationKind,
}

/// Extract every path mutated by a `bash` tool call's arguments.
pub(crate) fn mutated_paths(args: &Json, cx: &ToolCx) -> Vec<MutatedPath> {
    let Some(command) = util::str_arg(args, "command").filter(|cmd| !cmd.trim().is_empty()) else {
        return Vec::new();
    };
    let scratch = cx.scratch.map(|scratch| &**scratch);
    let cwd_arg = util::str_arg(args, "cwd").filter(|dir| !dir.trim().is_empty());
    let (mut cur_dir, line) = match cwd_arg {
        Some(raw) => (util::resolve_path_in(cx.cwd, raw, scratch), command),
        None => match cd::leading_cd(command, shell().kind == ShellKind::Bash) {
            Some((target, rest)) => (util::resolve_path_in(cx.cwd, &target, scratch), rest),
            None => (cx.cwd.to_path_buf(), command),
        },
    };
    let mut out = Vec::new();
    scan(line, &mut cur_dir, scratch, 0, &mut out);
    dedup(out)
}

fn dedup(items: Vec<MutatedPath>) -> Vec<MutatedPath> {
    let mut seen: Vec<(PathBuf, MutationKind)> = Vec::new();
    let mut out = Vec::new();
    for item in items {
        let key = (util::canonical_key(&item.path), item.kind);
        if !seen.contains(&key) {
            seen.push(key);
            out.push(item);
        }
    }
    out
}

/// Piped or redirected stdin material available to a command (for `git apply`
/// and `patch`).
#[derive(Default)]
struct StdinHint {
    /// Inline diff text (heredoc bodies or echoed/printf'd text).
    inline_texts: Vec<String>,
    /// Files redirected into stdin (`< file.patch`, `cat file.patch | …`).
    input_files: Vec<PathBuf>,
}

fn scan(source: &str, cur_dir: &mut PathBuf, scratch: Option<&Scratch>, depth: usize, out: &mut Vec<MutatedPath>) {
    if depth > MAX_DEPTH || source.trim().is_empty() {
        return;
    }
    let Some(tree) = parse(source) else { return };
    walk(tree.root_node(), source, cur_dir, scratch, depth, None, out);
}

fn walk(
    node: Node,
    source: &str,
    cur_dir: &mut PathBuf,
    scratch: Option<&Scratch>,
    depth: usize,
    stdin: Option<&StdinHint>,
    out: &mut Vec<MutatedPath>,
) {
    match node.kind() {
        "subshell" => {
            let mut inner_dir = cur_dir.clone();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, &mut inner_dir, scratch, depth, None, out);
            }
        }
        "redirected_statement" => {
            let mut hint = StdinHint::default();
            if let Some(prev) = stdin {
                hint.inline_texts.extend(prev.inline_texts.iter().cloned());
                hint.input_files.extend(prev.input_files.iter().cloned());
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "file_redirect" => inspect_redirect(child, source, cur_dir, scratch, &mut hint, out),
                    "heredoc_redirect" => collect_heredoc(child, source, &mut hint),
                    "herestring_redirect" => collect_herestring(child, source, &mut hint),
                    _ => {}
                }
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk(body, source, cur_dir, scratch, depth, Some(&hint), out);
            }
        }
        "pipeline" => {
            let mut cursor = node.walk();
            let stages: Vec<Node> = node.named_children(&mut cursor).collect();
            let mut piped: Option<StdinHint> = None;
            for (idx, stage) in stages.iter().enumerate() {
                let stage_hint = if idx == 0 { stdin } else { piped.as_ref() };
                walk(*stage, source, cur_dir, scratch, depth, stage_hint, out);
                piped = extract_pipe_source(*stage, source, cur_dir, scratch);
            }
        }
        "command" => {
            // Recurse into command/process substitutions embedded in arguments.
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "file_redirect" => {
                        let mut dummy = StdinHint::default();
                        inspect_redirect(child, source, cur_dir, scratch, &mut dummy, out);
                    }
                    _ => walk_substitutions(child, source, cur_dir, scratch, depth, out),
                }
            }
            analyze_command(node, source, cur_dir, scratch, depth, stdin, out);
        }
        "file_redirect" => {
            let mut dummy = StdinHint::default();
            inspect_redirect(node, source, cur_dir, scratch, &mut dummy, out);
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, cur_dir, scratch, depth, None, out);
            }
        }
    }
}

fn walk_substitutions(node: Node, source: &str, cur_dir: &Path, scratch: Option<&Scratch>, depth: usize, out: &mut Vec<MutatedPath>) {
    match node.kind() {
        "command_substitution" | "process_substitution" => {
            let mut inner_dir = cur_dir.to_path_buf();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, &mut inner_dir, scratch, depth, None, out);
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_substitutions(child, source, cur_dir, scratch, depth, out);
            }
        }
    }
}

fn collect_heredoc(node: Node, source: &str, hint: &mut StdinHint) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "heredoc_body"
            && let Ok(text) = child.utf8_text(source.as_bytes())
        {
            hint.inline_texts.push(text.to_owned());
        }
    }
}

fn collect_herestring(node: Node, source: &str, hint: &mut StdinHint) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        hint.inline_texts.push(value(child, source));
    }
}

fn inspect_redirect(node: Node, source: &str, cur_dir: &Path, scratch: Option<&Scratch>, hint: &mut StdinHint, out: &mut Vec<MutatedPath>) {
    let Some(destination) = node.child_by_field_name("destination") else { return };
    let operator = &source[node.start_byte()..destination.start_byte()];
    let target = value(destination, source);
    if operator.contains('>') {
        // Ignore fd duplications like `2>&1`, `1>&2`, `>&-`.
        let fd_dup = operator.contains(">&") && (target == "-" || target.bytes().all(|b| b.is_ascii_digit()));
        if !fd_dup {
            push_target(&target, MutationKind::Write, cur_dir, scratch, out);
        }
    } else if operator.contains('<') && !operator.contains("<<") && is_real_path(&target) {
        hint.input_files.push(util::resolve_path_in(cur_dir, &target, scratch));
    }
}

/// If a pipeline stage feeds a file or inline text into stdout (`cat foo.patch`,
/// `echo '...'`, `printf '...'`), return it for a downstream `git apply` / `patch`.
fn extract_pipe_source(stage: Node, source: &str, cur_dir: &Path, scratch: Option<&Scratch>) -> Option<StdinHint> {
    let cmd_node = match stage.kind() {
        "command" => stage,
        "redirected_statement" => stage.child_by_field_name("body").filter(|n| n.kind() == "command")?,
        _ => return None,
    };
    let (name, args) = command_words(cmd_node, source)?;
    let mut hint = StdinHint::default();
    match name.as_str() {
        "cat" => {
            for arg in args.iter().filter(|arg| !arg.starts_with('-')) {
                if is_real_path(arg) {
                    hint.input_files.push(util::resolve_path_in(cur_dir, arg, scratch));
                }
            }
        }
        "echo" | "printf" => {
            for arg in args.iter().filter(|arg| !arg.starts_with('-')) {
                hint.inline_texts.push(arg.clone());
            }
        }
        _ => return None,
    }
    (!hint.input_files.is_empty() || !hint.inline_texts.is_empty()).then_some(hint)
}

fn command_words(node: Node, source: &str) -> Option<(String, Vec<String>)> {
    let name_node = node.child_by_field_name("name")?;
    let mut words = vec![value(name_node, source)];
    let mut cursor = node.walk();
    words.extend(node.children_by_field_name("argument", &mut cursor).map(|arg| value(arg, source)));
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    let start = command_start(&refs);
    if start >= words.len() {
        return None;
    }
    let mut rest = words.split_off(start);
    let name = program(&rest.remove(0));
    Some((name, rest))
}

fn analyze_command(
    node: Node,
    source: &str,
    cur_dir: &mut PathBuf,
    scratch: Option<&Scratch>,
    depth: usize,
    stdin: Option<&StdinHint>,
    out: &mut Vec<MutatedPath>,
) {
    let Some((name, args)) = command_words(node, source) else { return };
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match name.as_str() {
        "cd" | "pushd" | "set-location" | "sl" => {
            if let Some(dir) = refs.iter().find(|arg| !arg.starts_with('-')).copied()
                && dir != "-"
                && is_real_path(dir)
            {
                *cur_dir = util::resolve_path_in(cur_dir, dir, scratch);
            }
        }
        "eval" => {
            let script = refs.join(" ");
            scan(&script, cur_dir, scratch, depth + 1, out);
        }
        "rm" | "unlink" | "del" | "erase" | "remove-item" | "ri" => {
            for target in positional_args(&refs, &[]) {
                push_target(target, MutationKind::Delete, cur_dir, scratch, out);
            }
        }
        "mv" | "move" | "move-item" => {
            analyze_move_or_copy(&name, &refs, true, cur_dir, scratch, out);
        }
        "cp" | "install" | "copy" | "copy-item" => {
            analyze_move_or_copy(&name, &refs, false, cur_dir, scratch, out);
        }
        "tee" => {
            for target in positional_args(&refs, &[]) {
                push_target(target, MutationKind::Write, cur_dir, scratch, out);
            }
        }
        "set-content" | "add-content" | "out-file" => {
            for target in
                positional_args(&refs, &["-value", "-encoding", "-filter", "-include", "-exclude", "-stream", "-width", "-delimiter"])
            {
                push_target(target, MutationKind::Write, cur_dir, scratch, out);
            }
        }
        "sed" => analyze_sed(&refs, cur_dir, scratch, out),
        "perl" | "ruby" => analyze_perl_or_ruby(&refs, cur_dir, scratch, out),
        "dd" => {
            for arg in &refs {
                if let Some(target) = arg.get(..3).filter(|k| k.eq_ignore_ascii_case("of=")).map(|_| &arg[3..]) {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            }
        }
        "truncate" => {
            for target in positional_args(&refs, &["-s", "--size", "-r", "--reference"]) {
                push_target(target, MutationKind::Write, cur_dir, scratch, out);
            }
        }
        "patch" => analyze_patch(&refs, cur_dir, scratch, stdin, out),
        "git" => analyze_git(&refs, cur_dir, scratch, stdin, out),
        "rustfmt" => {
            if !refs.contains(&"--check") {
                for target in positional_args(&refs, &["--edition", "--color", "--config", "--config-path", "--emit"]) {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            }
        }
        "gofmt" => {
            if refs.iter().any(|arg| *arg == "-w" || (is_short_cluster(arg) && arg.contains('w'))) {
                for target in positional_args(&refs, &["-r"]) {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            }
        }
        "prettier" => {
            if refs.iter().any(|arg| *arg == "-w" || *arg == "--write") {
                for target in positional_args(&refs, &["--config", "--ignore-path", "--parser", "--plugin", "--loglevel"]) {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            }
        }
        "clang-format" => {
            if refs.iter().any(|arg| *arg == "-i" || (is_short_cluster(arg) && arg.contains('i'))) {
                for target in positional_args(&refs, &["--style", "--assume-filename", "--fallback-style", "--lines"]) {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            }
        }
        "black" => {
            if !refs.iter().any(|arg| matches!(*arg, "--check" | "--diff")) {
                for target in
                    positional_args(&refs, &["-l", "--line-length", "-t", "--target-version", "--config", "--include", "--exclude"])
                {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            }
        }
        "ruff" => {
            let sub = refs.first().copied();
            if sub == Some("format") && !refs.iter().any(|arg| matches!(*arg, "--check" | "--diff")) {
                for target in positional_args(&refs[1..], &["--config", "--line-length", "--target-version", "--exclude"]) {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            } else if sub == Some("check") && refs.contains(&"--fix") {
                for target in positional_args(&refs[1..], &["--config", "--select", "--ignore", "--exclude", "--output-format"]) {
                    push_target(target, MutationKind::Write, cur_dir, scratch, out);
                }
            }
        }
        shell_name if SHELLS.contains(&shell_name) => {
            if let Some(script) = shell_script(shell_name, &refs) {
                let mut inner_dir = cur_dir.clone();
                scan(&script, &mut inner_dir, scratch, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// Extract positional arguments, skipping options and values of `value_flags`.
fn positional_args<'a>(args: &[&'a str], value_flags: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if options && arg == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && arg.starts_with('-') && arg.len() > 1 {
            if !arg.contains('=') && value_flags.iter().any(|flag| flag.eq_ignore_ascii_case(arg)) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        out.push(arg);
        i += 1;
    }
    out
}

fn analyze_move_or_copy(name: &str, args: &[&str], is_move: bool, cur_dir: &Path, scratch: Option<&Scratch>, out: &mut Vec<MutatedPath>) {
    let mut target_dir: Option<&str> = None;
    let mut dest_is_file = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        let lower = arg.to_ascii_lowercase();
        if options && arg == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && arg.starts_with('-') && arg.len() > 1 {
            if arg == "-t" || arg == "--target-directory" {
                target_dir = args.get(i + 1).copied();
                dest_is_file = false;
                i += 2;
                continue;
            }
            if matches!(name, "copy-item" | "move-item") && lower == "-destination" {
                target_dir = args.get(i + 1).copied();
                dest_is_file = true;
                i += 2;
                continue;
            }
            if let Some(dir) = arg.strip_prefix("--target-directory=") {
                target_dir = Some(dir);
                dest_is_file = false;
                i += 1;
                continue;
            }
            if matches!(arg, "-S" | "--suffix" | "-m" | "--mode" | "-o" | "--owner" | "-g" | "--group") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positionals.push(arg);
        i += 1;
    }
    if let Some(dir) = target_dir {
        for src in &positionals {
            if is_move {
                push_target(src, MutationKind::Delete, cur_dir, scratch, out);
            }
        }
        if is_real_path(dir) {
            let dir_path = util::resolve_path_in(cur_dir, dir, scratch);
            let into_dir = !dest_is_file || dir.ends_with('/') || dir.ends_with('\\') || dir_path.is_dir() || positionals.len() > 1;
            if into_dir {
                for src in positionals {
                    if let Some(name) = Path::new(src).file_name() {
                        push_resolved(dir_path.join(name), MutationKind::Write, out);
                    }
                }
            } else {
                push_resolved(dir_path, MutationKind::Write, out);
            }
        }
        return;
    }
    if positionals.len() < 2 {
        return;
    }
    let dst = positionals[positionals.len() - 1];
    let sources = &positionals[..positionals.len() - 1];
    if is_move {
        for src in sources {
            push_target(src, MutationKind::Delete, cur_dir, scratch, out);
        }
    }
    if !is_real_path(dst) {
        return;
    }
    let dst_resolved = util::resolve_path_in(cur_dir, dst, scratch);
    let dst_is_dir = dst.ends_with('/') || dst.ends_with('\\') || dst_resolved.is_dir() || sources.len() > 1;
    if dst_is_dir {
        for src in sources {
            if let Some(name) = Path::new(src).file_name() {
                push_resolved(dst_resolved.join(name), MutationKind::Write, out);
            }
        }
    } else {
        push_resolved(dst_resolved, MutationKind::Write, out);
    }
}

fn analyze_sed(args: &[&str], cur_dir: &Path, scratch: Option<&Scratch>, out: &mut Vec<MutatedPath>) {
    let mut in_place = false;
    let mut has_expr = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if options && arg == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && arg.starts_with('-') && arg.len() > 1 {
            if arg == "-i" {
                in_place = true;
                // BSD/macOS `sed -i '' 's/a/b/' file` or `sed -i .bak 's/a/b/' file`.
                if let Some(&next) = args.get(i + 1) {
                    let remaining_after = args.len().saturating_sub(i + 2);
                    let looks_like_backup = next.is_empty()
                        || (next.starts_with('.')
                            && next != "."
                            && next != ".."
                            && !next.contains('/')
                            && !next.contains('\\')
                            && remaining_after >= 2);
                    if looks_like_backup {
                        i += 2;
                        continue;
                    }
                }
                i += 1;
                continue;
            }
            if arg == "--in-place"
                || arg.starts_with("--in-place=")
                || arg.starts_with("-i")
                || (is_short_cluster(arg) && arg.contains('i'))
            {
                in_place = true;
                i += 1;
                continue;
            }
            if matches!(arg, "-e" | "--expression" | "-f" | "--file") {
                has_expr = true;
                i += 2;
                continue;
            }
            if arg.starts_with("-e") || arg.starts_with("--expression=") || arg.starts_with("-f") || arg.starts_with("--file=") {
                has_expr = true;
                i += 1;
                continue;
            }
            if matches!(arg, "-l" | "--line-length") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positionals.push(arg);
        i += 1;
    }
    if !in_place {
        return;
    }
    let targets = if has_expr { positionals.as_slice() } else { positionals.get(1..).unwrap_or(&[]) };
    for target in targets {
        push_target(target, MutationKind::Write, cur_dir, scratch, out);
    }
}

fn analyze_perl_or_ruby(args: &[&str], cur_dir: &Path, scratch: Option<&Scratch>, out: &mut Vec<MutatedPath>) {
    let mut in_place = false;
    let mut has_expr = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if options && arg == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && arg.starts_with('-') && arg.len() > 1 {
            if arg.starts_with("-i") || (is_short_cluster(arg) && arg.contains('i')) {
                in_place = true;
                if arg.ends_with('e') || arg.ends_with('E') {
                    has_expr = true;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if matches!(arg, "-e" | "-E") || (is_short_cluster(arg) && (arg.ends_with('e') || arg.ends_with('E'))) {
                has_expr = true;
                i += 2;
                continue;
            }
            if matches!(arg, "-I" | "-M" | "-F" | "-r") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positionals.push(arg);
        i += 1;
    }
    if !in_place {
        return;
    }
    let targets = if has_expr { positionals.as_slice() } else { positionals.get(1..).unwrap_or(&[]) };
    for target in targets {
        push_target(target, MutationKind::Write, cur_dir, scratch, out);
    }
}

fn analyze_git(args: &[&str], cur_dir: &Path, scratch: Option<&Scratch>, stdin: Option<&StdinHint>, out: &mut Vec<MutatedPath>) {
    let mut git_dir = cur_dir.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if arg == "-C" {
            if let Some(dir) = args.get(i + 1)
                && is_real_path(dir)
            {
                git_dir = util::resolve_path_in(&git_dir, dir, scratch);
            }
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("-C") {
            if is_real_path(dir) {
                git_dir = util::resolve_path_in(&git_dir, dir, scratch);
            }
            i += 1;
            continue;
        }
        if matches!(arg, "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let Some(&sub) = args.get(i) else { return };
    let rest = &args[i + 1..];
    match sub {
        "mv" => analyze_move_or_copy("mv", rest, true, &git_dir, scratch, out),
        "rm" => {
            for target in positional_args(rest, &["--pathspec-from-file"]) {
                push_target(target, MutationKind::Delete, &git_dir, scratch, out);
            }
        }
        "apply" => {
            let read_only = rest.iter().any(|arg| matches!(*arg, "--check" | "--stat" | "--numstat" | "--summary"));
            if read_only {
                return;
            }
            let strip = parse_strip_level(rest).unwrap_or(1);
            let mut patch_files: Vec<PathBuf> =
                positional_args(rest, &["-p", "-C", "--whitespace", "--directory", "--include", "--exclude"])
                    .into_iter()
                    .filter(|arg| *arg != "-" && is_real_path(arg))
                    .map(|arg| util::resolve_path_in(&git_dir, arg, scratch))
                    .collect();
            let mut inline_texts = Vec::new();
            if let Some(hint) = stdin {
                patch_files.extend(hint.input_files.iter().cloned());
                inline_texts.extend(hint.inline_texts.iter().cloned());
            }
            for patch in patch_files {
                if let Ok(text) = std::fs::read_to_string(&patch) {
                    emit_diff_paths(&text, strip, &git_dir, scratch, out);
                }
            }
            for text in inline_texts {
                emit_diff_paths(&text, strip, &git_dir, scratch, out);
            }
        }
        "restore" => {
            let staged_only =
                rest.iter().any(|arg| matches!(*arg, "--staged" | "-S")) && !rest.iter().any(|arg| matches!(*arg, "--worktree" | "-W"));
            if !staged_only {
                for target in positional_args(rest, &["-s", "--source", "--conflict", "--pathspec-from-file"]) {
                    push_target(target, MutationKind::Write, &git_dir, scratch, out);
                }
            }
        }
        "checkout" => {
            if let Some(sep) = rest.iter().position(|arg| *arg == "--") {
                for target in &rest[sep + 1..] {
                    push_target(target, MutationKind::Write, &git_dir, scratch, out);
                }
            }
        }
        _ => {}
    }
}

fn analyze_patch(args: &[&str], cur_dir: &Path, scratch: Option<&Scratch>, stdin: Option<&StdinHint>, out: &mut Vec<MutatedPath>) {
    if args.iter().any(|arg| matches!(*arg, "--dry-run")) {
        return;
    }
    let strip = parse_strip_level(args).unwrap_or(0);
    let mut patch_files = Vec::new();
    let mut positionals = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if options && arg == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && arg.starts_with('-') && arg.len() > 1 {
            if arg == "-i" || arg == "--input" {
                if let Some(path) = args.get(i + 1)
                    && is_real_path(path)
                {
                    patch_files.push(util::resolve_path_in(cur_dir, path, scratch));
                }
                i += 2;
                continue;
            }
            if let Some(path) = arg.strip_prefix("--input=") {
                if is_real_path(path) {
                    patch_files.push(util::resolve_path_in(cur_dir, path, scratch));
                }
                i += 1;
                continue;
            }
            if matches!(arg, "-p" | "--strip" | "-d" | "--directory" | "-o" | "--output" | "-r" | "--reject-file" | "-F" | "--fuzz") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positionals.push(arg);
        i += 1;
    }
    // `patch [origfile [patchfile]]`
    if let Some(target) = positionals.first() {
        push_target(target, MutationKind::Write, cur_dir, scratch, out);
    }
    if let Some(patch_arg) = positionals.get(1)
        && is_real_path(patch_arg)
    {
        patch_files.push(util::resolve_path_in(cur_dir, patch_arg, scratch));
    }
    let mut inline_texts = Vec::new();
    if let Some(hint) = stdin {
        patch_files.extend(hint.input_files.iter().cloned());
        inline_texts.extend(hint.inline_texts.iter().cloned());
    }
    for patch in patch_files {
        if let Ok(text) = std::fs::read_to_string(&patch) {
            emit_diff_paths(&text, strip, cur_dir, scratch, out);
        }
    }
    for text in inline_texts {
        emit_diff_paths(&text, strip, cur_dir, scratch, out);
    }
}

fn parse_strip_level(args: &[&str]) -> Option<usize> {
    for (idx, arg) in args.iter().enumerate() {
        if *arg == "-p" || *arg == "--strip" {
            return args.get(idx + 1).and_then(|n| n.parse().ok());
        }
        if let Some(rest) = arg.strip_prefix("-p")
            && let Ok(n) = rest.parse()
        {
            return Some(n);
        }
        if let Some(rest) = arg.strip_prefix("--strip=")
            && let Ok(n) = rest.parse()
        {
            return Some(n);
        }
    }
    None
}

/// Extract file paths touched by a unified diff (`---` / `+++` / `diff --git`).
fn emit_diff_paths(text: &str, strip: usize, cur_dir: &Path, scratch: Option<&Scratch>, out: &mut Vec<MutatedPath>) {
    let mut pending_old: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let mut parts = rest.split_whitespace();
            if let (Some(a), Some(b)) = (parts.next(), parts.next()) {
                let old = clean_diff_path(a, strip);
                let new = clean_diff_path(b, strip);
                if let (Some(old), Some(new)) = (old, new) {
                    if old != new {
                        push_target(&old, MutationKind::Delete, cur_dir, scratch, out);
                        push_target(&new, MutationKind::Write, cur_dir, scratch, out);
                    } else {
                        push_target(&new, MutationKind::Write, cur_dir, scratch, out);
                    }
                }
            }
            pending_old = None;
        } else if let Some(rest) = line.strip_prefix("--- ") {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            pending_old = (path != "/dev/null").then(|| clean_diff_path(path, strip)).flatten();
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            let new = (path != "/dev/null").then(|| clean_diff_path(path, strip)).flatten();
            match (pending_old.take(), new) {
                (Some(old), None) => push_target(&old, MutationKind::Delete, cur_dir, scratch, out),
                (None, Some(new)) => push_target(&new, MutationKind::Write, cur_dir, scratch, out),
                (Some(old), Some(new)) if old != new => {
                    push_target(&old, MutationKind::Delete, cur_dir, scratch, out);
                    push_target(&new, MutationKind::Write, cur_dir, scratch, out);
                }
                (_, Some(new)) => push_target(&new, MutationKind::Write, cur_dir, scratch, out),
                (None, None) => {}
            }
        }
    }
}

fn clean_diff_path(raw: &str, strip: usize) -> Option<String> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() || raw == "/dev/null" {
        return None;
    }
    let mut path = raw;
    for _ in 0..strip {
        if let Some((_, rest)) = path.split_once('/') {
            path = rest;
        } else {
            break;
        }
    }
    (!path.is_empty()).then(|| path.to_owned())
}

fn is_real_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "-" {
        return false;
    }
    if trimmed.contains('$') || trimmed.contains('`') || (trimmed.contains('%') && trimmed.matches('%').count() >= 2) {
        return false;
    }
    let lower = trimmed.replace('\\', "/").to_ascii_lowercase();
    !matches!(lower.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty" | "nul" | "con")
}

fn push_target(raw: &str, kind: MutationKind, cur_dir: &Path, scratch: Option<&Scratch>, out: &mut Vec<MutatedPath>) {
    if !is_real_path(raw) {
        return;
    }
    push_resolved(util::resolve_path_in(cur_dir, raw.trim(), scratch), kind, out);
}

fn push_resolved(path: PathBuf, kind: MutationKind, out: &mut Vec<MutatedPath>) {
    out.push(MutatedPath { path, kind });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::testing::Harness;

    fn paths_of(h: &Harness, cmd: &str) -> Vec<(String, MutationKind)> {
        mutated_paths(&json!({ "command": cmd }), &h.cx())
            .into_iter()
            .map(|m| {
                let rel = m.path.strip_prefix(&h.root).unwrap_or(&m.path).to_string_lossy().replace('\\', "/");
                (rel, m.kind)
            })
            .collect()
    }

    #[test]
    fn detects_sed_rm_mv_cp_tee_redirects_and_git_apply() {
        let h = Harness::new();
        h.write_file("src/api.rs", "fn a() {}\n");
        h.write_file("fix.patch", "--- a/src/api.rs\n+++ b/src/api.rs\n@@ -1 +1 @@\n-fn a() {}\n+fn b() {}\n");

        assert_eq!(paths_of(&h, "sed -i 's/a/b/' src/api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "sed -i '' 's/a/b/' src/api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "sed -i.bak -e 's/a/b/' src/api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "rm -f src/api.rs"), vec![("src/api.rs".into(), MutationKind::Delete)]);
        assert_eq!(
            paths_of(&h, "mv src/api.rs src/api2.rs"),
            vec![("src/api.rs".into(), MutationKind::Delete), ("src/api2.rs".into(), MutationKind::Write)]
        );
        assert_eq!(paths_of(&h, "cp other.rs src/api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "echo hi > src/api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "echo hi >> src/api.rs 2>&1"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "echo hi | tee -a src/api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "git apply fix.patch"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(
            paths_of(&h, "git apply <<'EOF'\n--- a/src/api.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-fn a() {}\nEOF"),
            vec![("src/api.rs".into(), MutationKind::Delete)]
        );
        assert_eq!(
            paths_of(&h, "git mv src/api.rs src/moved.rs"),
            vec![("src/api.rs".into(), MutationKind::Delete), ("src/moved.rs".into(), MutationKind::Write)]
        );
        assert_eq!(paths_of(&h, "cd src && sed -i 's/a/b/' api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "bash -c \"rm src/api.rs\""), vec![("src/api.rs".into(), MutationKind::Delete)]);
        assert_eq!(paths_of(&h, "Set-Content -Path src/api.rs -Value 'hi'"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(
            paths_of(&h, "Add-Content -LiteralPath src/api.rs -Encoding utf8 -Value 'hi'"),
            vec![("src/api.rs".into(), MutationKind::Write)]
        );
        assert_eq!(paths_of(&h, "Out-File -FilePath src/api.rs -Encoding utf8"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(
            paths_of(&h, "Move-Item -Destination src/moved.rs -Path src/api.rs"),
            vec![("src/api.rs".into(), MutationKind::Delete), ("src/moved.rs".into(), MutationKind::Write)]
        );
        assert_eq!(paths_of(&h, "Set-Location src && sed -i 's/a/b/' api.rs"), vec![("src/api.rs".into(), MutationKind::Write)]);
        assert_eq!(paths_of(&h, "eval 'rm -f src/api.rs'"), vec![("src/api.rs".into(), MutationKind::Delete)]);
    }

    #[test]
    fn ignores_read_only_commands_and_quoted_text() {
        let h = Harness::new();
        assert!(paths_of(&h, "sed 's/a/b/' src/api.rs").is_empty());
        assert!(paths_of(&h, "cat src/api.rs | grep fn").is_empty());
        assert!(paths_of(&h, "echo 'rm -f src/api.rs'").is_empty());
        assert!(paths_of(&h, "cargo test --locked 2>&1").is_empty());
        assert!(paths_of(&h, "echo ok > /dev/null 2>&1").is_empty());
        assert!(paths_of(&h, "git apply --check fix.patch").is_empty());
        assert!(paths_of(&h, "rustfmt --check src/api.rs").is_empty());
    }
}
