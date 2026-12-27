//! Runtime ownership (`AgentLimits::owns`) enforcement for `bash`.
//!
//! Parses the command line with `tree-sitter-bash` (matching [`super::critical`])
//! and checks every mutated file path — output redirections (`>`, `>>`, `&>`,
//! `<>`), in-place editors (`sed -i`, `perl -i`), file mutators (`rm`, `mv`,
//! `cp`, `install`, `tee`, `touch`, `truncate`, `mkdir`, `ln`, `chmod`,
//! `chown`, `dd of=...`, `patch`, `git rm`/`mv`/`restore`/`checkout --`), and
//! nested shell scripts (`sh -c`, `bash -c`, `cmd /c`, `powershell -Command`) —
//! against [`ToolCx::owns`] BEFORE spawning any shell process.

use std::path::{Path, PathBuf};

use tree_sitter::{Node, Parser, Tree};

use super::critical::{command_start, shell_script};
use crate::tools::{ToolCx, ownership_violation_message, util};

const MAX_DEPTH: usize = 4;

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "fish"];
const REMOVERS: &[&str] = &["rm", "unlink", "rmdir", "shred", "del", "erase", "rd", "remove-item", "ri"];
const MOVERS: &[&str] = &["mv", "move", "move-item"];
const COPIERS: &[&str] = &["cp", "install", "copy", "xcopy", "copy-item"];
const ALL_ARG_WRITERS: &[&str] = &["tee", "touch", "truncate", "mkdir", "mkfifo", "mknod", "set-content", "add-content", "out-file"];

/// Check that every path mutated by `command` (starting in `dir`) stays within
/// `cx.owns`. Returns `Ok(())` immediately when `cx.owns` is empty.
pub(super) fn check_command(command: &str, dir: &Path, cx: &ToolCx) -> Result<(), String> {
    if cx.owns.is_empty() || command.trim().is_empty() {
        return Ok(());
    }
    let mut cur_dir = Some(dir.to_path_buf());
    scan(command, 0, &mut cur_dir, cx)
}

fn scan(source: &str, depth: usize, cur_dir: &mut Option<PathBuf>, cx: &ToolCx) -> Result<(), String> {
    if source.trim().is_empty() {
        return Ok(());
    }
    if depth > MAX_DEPTH {
        return Err(ownership_violation_message("<nested shell depth exceeded>", cx.owns));
    }
    let Some(tree) = parse(source) else {
        return Err(ownership_violation_message("<unparseable shell command>", cx.owns));
    };
    walk(tree.root_node(), source, depth, cur_dir, cx)
}

fn check_target(dir: Option<&Path>, raw: &str, cx: &ToolCx) -> Result<(), String> {
    if raw.contains('$') || raw.contains('`') {
        return Err(ownership_violation_message(raw, cx.owns));
    }
    let Some(dir) = dir else {
        return Err(ownership_violation_message(raw, cx.owns));
    };
    cx.check_owns_bash_target(dir, raw)
}

fn resolve_dir_change(cur_dir: &Option<PathBuf>, target: &str, cx: &ToolCx) -> Option<PathBuf> {
    if target.is_empty() || target.contains('$') || target.contains('`') {
        return None;
    }
    if let Some(base) = cur_dir.as_deref() {
        return Some(util::resolve_path_in(base, target, cx.scratch.map(|s| &**s)));
    }
    if Path::new(target).is_absolute() || target == "~" || target.starts_with("~/") || target.starts_with("~\\") {
        return Some(util::resolve_path_in(cx.cwd, target, cx.scratch.map(|s| &**s)));
    }
    None
}

fn update_dir(cur_dir: &mut Option<PathBuf>, args: &[&str], cx: &ToolCx) {
    let mut target: Option<&str> = None;
    let mut options = true;
    for &a in args {
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            continue;
        }
        target = Some(a);
        break;
    }
    match target {
        None => *cur_dir = util::home_dir(),
        Some("-") => *cur_dir = None,
        Some(t) => *cur_dir = resolve_dir_change(cur_dir, t, cx),
    }
}

fn parse(source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_bash::LANGUAGE.into()).ok()?;
    parser.parse(source, None)
}

/// Walk AST in source order so sequential `cd <dir> && <cmd>` updates `cur_dir`
/// while subshells (`(...)`, `$(...)`) keep their own copy of `cur_dir`.
fn walk(node: Node, source: &str, depth: usize, cur_dir: &mut Option<PathBuf>, cx: &ToolCx) -> Result<(), String> {
    match node.kind() {
        "subshell" | "command_substitution" | "process_substitution" | "function_definition" => {
            let mut scoped_dir = cur_dir.clone();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, depth, &mut scoped_dir, cx)?;
            }
            return Ok(());
        }
        "pipeline" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                let mut scoped_dir = cur_dir.clone();
                walk(child, source, depth, &mut scoped_dir, cx)?;
            }
            return Ok(());
        }
        "file_redirect" => {
            check_redirect(node, source, cur_dir.as_deref(), cx)?;
        }
        "command" => {
            check_cmd_node(node, source, depth, cur_dir, cx)?;
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, source, depth, cur_dir, cx)?;
    }
    Ok(())
}

fn check_redirect(node: Node, source: &str, dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    let Some(destination) = node.child_by_field_name("destination") else {
        return Ok(());
    };
    let operator = &source[node.start_byte()..destination.start_byte()];
    if !operator.contains('>') {
        return Ok(());
    }
    let target = value(destination, source);
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    // Skip file-descriptor duplications (`2>&1`, `>&2`, `>&-`).
    if operator.trim_end().ends_with(">&") && (trimmed == "-" || trimmed.bytes().all(|b| b.is_ascii_digit())) {
        return Ok(());
    }
    if is_harmless_device(trimmed) {
        return Ok(());
    }
    check_target(dir, trimmed, cx)
}

fn check_cmd_node(node: Node, source: &str, depth: usize, cur_dir: &mut Option<PathBuf>, cx: &ToolCx) -> Result<(), String> {
    let Some(name_node) = node.child_by_field_name("name") else {
        return Ok(());
    };
    let mut words = vec![value(name_node, source)];
    let mut cursor = node.walk();
    words.extend(node.children_by_field_name("argument", &mut cursor).map(|arg| value(arg, source)));
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    let start = command_start(&refs);
    if start >= words.len() {
        return Ok(());
    }
    let name = program(&words[start]);
    let args: Vec<&str> = words[start + 1..].iter().map(String::as_str).collect();

    match name.as_str() {
        "cd" | "pushd" => {
            update_dir(cur_dir, &args, cx);
        }
        "popd" => {
            *cur_dir = None;
        }
        "eval" => {
            let script_args = if args.first().copied() == Some("--") { &args[1..] } else { &args[..] };
            let script = script_args.join(" ");
            if !script.trim().is_empty() {
                scan(&script, depth + 1, cur_dir, cx)?;
                if script.contains('$') || script.contains('`') {
                    return Err(ownership_violation_message(&script, cx.owns));
                }
            }
        }
        n if REMOVERS.contains(&n) => {
            for target in positional_args(&args, &[], &[]) {
                check_target(cur_dir.as_deref(), target, cx)?;
            }
        }
        n if MOVERS.contains(&n) => {
            check_move(&args, cur_dir.as_deref(), cx)?;
        }
        n if COPIERS.contains(&n) => {
            check_copy(&args, cur_dir.as_deref(), cx)?;
        }
        n if ALL_ARG_WRITERS.contains(&n) => {
            let targets = match n {
                "truncate" => positional_args(&args, &["-s", "-r"], &["--size", "--reference"]),
                "mkdir" => positional_args(&args, &["-m", "-Z"], &["--mode", "--context"]),
                "set-content" | "add-content" | "out-file" => powershell_path_args(&args),
                _ => positional_args(&args, &[], &[]),
            };
            for target in targets {
                if n == "tee" && target == "-" {
                    continue;
                }
                if !is_harmless_device(target) {
                    check_target(cur_dir.as_deref(), target, cx)?;
                }
            }
        }
        "ln" => {
            check_ln(&args, cur_dir.as_deref(), cx)?;
        }
        "chmod" | "chown" | "chgrp" => {
            let has_ref = args.iter().any(|a| a.starts_with("--reference"));
            let pos = positional_args(&args, &[], &["--reference"]);
            let targets = if has_ref {
                &pos[..]
            } else if pos.len() > 1 {
                &pos[1..]
            } else {
                &[]
            };
            for target in targets {
                check_target(cur_dir.as_deref(), target, cx)?;
            }
        }
        "sed" => {
            for target in sed_in_place_targets(&args) {
                check_target(cur_dir.as_deref(), target, cx)?;
            }
        }
        "perl" => {
            for target in perl_in_place_targets(&args) {
                check_target(cur_dir.as_deref(), target, cx)?;
            }
        }
        "dd" => {
            for arg in &args {
                if let Some(target) = arg.get(..3).filter(|k| k.eq_ignore_ascii_case("of=")).map(|_| &arg[3..])
                    && !target.is_empty()
                    && !is_harmless_device(target)
                {
                    check_target(cur_dir.as_deref(), target, cx)?;
                }
            }
        }
        "patch" => {
            check_patch(&args, cur_dir.as_deref(), cx)?;
        }
        "git" => {
            check_git(&args, cur_dir.as_deref(), cx)?;
        }
        n if SHELLS.contains(&n) || matches!(n, "cmd" | "powershell" | "pwsh") => {
            if let Some(script) = shell_script(n, &args) {
                let mut nested_dir = cur_dir.clone();
                scan(&script, depth + 1, &mut nested_dir, cx)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_move(args: &[&str], dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    let target_dir = target_dir_option(args);
    let pos = positional_args(args, &["-t", "-S"], &["--target-directory", "--suffix", "--backup"]);
    if let Some(td) = target_dir {
        for src in &pos {
            check_target(dir, src, cx)?;
            check_dest_in_dir(td, src, dir, cx)?;
        }
        if pos.is_empty() {
            check_target(dir, td, cx)?;
        }
        return Ok(());
    }
    if pos.len() >= 2 {
        let (sources, dest) = (&pos[..pos.len() - 1], pos[pos.len() - 1]);
        for src in sources {
            check_target(dir, src, cx)?;
        }
        check_copy_or_move_dest(sources, dest, dir, cx)?;
    } else if let Some(&only) = pos.first() {
        check_target(dir, only, cx)?;
    }
    Ok(())
}

fn check_copy(args: &[&str], dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    let target_dir = target_dir_option(args);
    let pos = positional_args(
        args,
        &["-t", "-S", "-m", "-o", "-g"],
        &["--target-directory", "--suffix", "--backup", "--mode", "--owner", "--group"],
    );
    if let Some(td) = target_dir {
        for src in &pos {
            check_dest_in_dir(td, src, dir, cx)?;
        }
        if pos.is_empty() {
            check_target(dir, td, cx)?;
        }
        return Ok(());
    }
    if pos.len() >= 2 {
        let (sources, dest) = (&pos[..pos.len() - 1], pos[pos.len() - 1]);
        check_copy_or_move_dest(sources, dest, dir, cx)?;
    }
    Ok(())
}

fn check_ln(args: &[&str], dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    let target_dir = target_dir_option(args);
    let pos = positional_args(args, &["-t", "-S"], &["--target-directory", "--suffix", "--backup"]);
    if let Some(td) = target_dir {
        for src in &pos {
            check_dest_in_dir(td, src, dir, cx)?;
        }
        return Ok(());
    }
    match pos.as_slice() {
        [] => Ok(()),
        [only] => {
            if only.contains('$') || only.contains('`') {
                return Err(ownership_violation_message(only, cx.owns));
            }
            if let Some(name) = Path::new(only).file_name().and_then(|n| n.to_str()) {
                check_target(dir, name, cx)?;
            }
            Ok(())
        }
        [sources @ .., dest] => check_copy_or_move_dest(sources, dest, dir, cx),
    }
}

fn check_copy_or_move_dest(sources: &[&str], dest: &str, dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    if dest.contains('$') || dest.contains('`') {
        return Err(ownership_violation_message(dest, cx.owns));
    }
    let Some(base) = dir else {
        return Err(ownership_violation_message(dest, cx.owns));
    };
    let dest_abs = util::resolve_path_in(base, dest, cx.scratch.map(|s| &**s));
    let into_dir = dest.ends_with(['/', '\\']) || dest_abs.is_dir() || sources.len() > 1;
    if into_dir {
        for src in sources {
            check_dest_in_dir(dest, src, Some(base), cx)?;
        }
        Ok(())
    } else {
        check_target(Some(base), dest, cx)
    }
}

fn check_dest_in_dir(dest_dir: &str, src: &str, dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    if src.contains('$') || src.contains('`') {
        return Err(ownership_violation_message(src, cx.owns));
    }
    let base = Path::new(src).file_name().and_then(|n| n.to_str());
    match base {
        Some(name) if !name.is_empty() => {
            let combined = format!("{}/{}", dest_dir.trim_end_matches(['/', '\\']), name);
            check_target(dir, &combined, cx)
        }
        _ => check_target(dir, dest_dir, cx),
    }
}

fn target_dir_option<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "--" {
            break;
        }
        if a == "-t" || a == "--target-directory" {
            return args.get(i + 1).copied();
        }
        if let Some(val) = a.strip_prefix("--target-directory=") {
            return Some(val);
        }
        if a.starts_with("-t") && a.len() > 2 && !a.starts_with("--") {
            return Some(&a[2..]);
        }
        i += 1;
    }
    None
}

/// Extract positional arguments while skipping flags and value-taking options.
fn positional_args<'a>(args: &[&'a str], short_val: &[&str], long_val: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && a.starts_with("--") {
            if !a.contains('=') && long_val.contains(&a) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            if short_val.contains(&a) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        out.push(a);
        i += 1;
    }
    out
}

/// Extract target file paths from PowerShell `Set-Content` / `Add-Content` / `Out-File`.
fn powershell_path_args<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        let lower = a.to_ascii_lowercase();
        if matches!(lower.as_str(), "-path" | "-literalpath" | "-filepath") {
            if let Some(&val) = args.get(i + 1) {
                out.push(val);
                i += 2;
                continue;
            }
        } else if lower.starts_with('-') {
            if matches!(lower.as_str(), "-value" | "-encoding" | "-inputobject" | "-width") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        } else {
            out.push(a);
        }
        i += 1;
    }
    out
}

/// Extract target file paths when `sed` is invoked with `-i` / `--in-place`.
/// Handles both GNU (`sed -i 's/a/b/' file`) and BSD/macOS (`sed -i '' 's/a/b/' file`,
/// `sed -i .bak 's/a/b/' file`, `sed -i.bak 's/a/b/' file`, `sed -i -e '...' file`).
fn sed_in_place_targets<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut in_place = false;
    let mut bare_i_followed_by_empty = false;
    let mut bare_i_next_index: Option<usize> = None;
    let mut has_explicit_script = false;
    let mut positional: Vec<(usize, &'a str)> = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && (a == "--in-place" || a.starts_with("--in-place=")) {
            in_place = true;
            i += 1;
            continue;
        }
        if options && (a == "-e" || a == "--expression" || a == "-f" || a == "--file") {
            has_explicit_script = true;
            i += 2;
            continue;
        }
        if options && (a.starts_with("--expression=") || a.starts_with("--file=")) {
            has_explicit_script = true;
            i += 1;
            continue;
        }
        if options && a == "-i" {
            in_place = true;
            if args.get(i + 1).is_some_and(|next| next.is_empty()) {
                bare_i_followed_by_empty = true;
                i += 2;
                continue;
            }
            bare_i_next_index = Some(i + 1);
            i += 1;
            continue;
        }
        if options && a.starts_with("-i") && !a.starts_with("--") {
            // `-i.bak` or `-i''` (suffix attached directly to `-i`).
            in_place = true;
            i += 1;
            continue;
        }
        if options && is_short_cluster(a) {
            if a.contains('i') {
                in_place = true;
                if a.ends_with('i') && args.get(i + 1).is_some_and(|next| next.is_empty()) {
                    bare_i_followed_by_empty = true;
                    i += 2;
                    continue;
                }
            }
            if a.contains('e') || a.contains('f') {
                has_explicit_script = true;
                if a.ends_with('e') || a.ends_with('f') {
                    i += 2;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            i += 1;
            continue;
        }
        positional.push((i, a));
        i += 1;
    }
    if !in_place {
        return Vec::new();
    }
    let _ = bare_i_followed_by_empty;
    let mut slice = positional.as_slice();
    // Handle BSD/macOS `sed -i .bak 's/a/b/' file`: 3+ positionals where the arg right after `-i` is a backup suffix like `.bak`.
    if !has_explicit_script
        && slice.len() >= 3
        && bare_i_next_index.is_some_and(|idx| slice[0].0 == idx)
        && slice[0].1.starts_with('.')
        && !slice[0].1.contains('/')
    {
        slice = &slice[1..];
    }
    if !has_explicit_script && !slice.is_empty() {
        // First remaining positional arg is the sed script expression.
        slice = &slice[1..];
    }
    slice.iter().map(|&(_, arg)| arg).filter(|a| !a.is_empty()).collect()
}

fn perl_in_place_targets<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut in_place = false;
    let mut has_script = false;
    let mut pos = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && matches!(a, "-e" | "-E") {
            has_script = true;
            i += 2;
            continue;
        }
        if options && a.starts_with("-i") && !a.starts_with("--") {
            in_place = true;
            i += 1;
            continue;
        }
        if options && is_short_cluster(a) {
            if a.contains('i') {
                in_place = true;
            }
            if a.contains('e') || a.contains('E') {
                has_script = true;
                if a.ends_with('e') || a.ends_with('E') {
                    i += 2;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            i += 1;
            continue;
        }
        pos.push(a);
        i += 1;
    }
    if !in_place {
        return Vec::new();
    }
    if !has_script && !pos.is_empty() {
        pos.remove(0);
    }
    pos
}

fn check_patch(args: &[&str], dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    let mut work_dir = dir.map(Path::to_path_buf);
    let mut out_file: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "-d" || a == "--directory" {
            if let Some(&d) = args.get(i + 1) {
                work_dir = resolve_dir_change(&work_dir, d, cx);
            }
            i += 2;
            continue;
        }
        if a == "-o" || a == "--output" {
            out_file = args.get(i + 1).copied();
            i += 2;
            continue;
        }
        if let Some(val) = a.strip_prefix("--output=") {
            out_file = Some(val);
        }
        i += 1;
    }
    if let Some(out) = out_file {
        check_target(work_dir.as_deref(), out, cx)?;
    }
    let pos = positional_args(
        args,
        &["-p", "-i", "-o", "-d", "-r", "-B", "-Y", "-z", "-F", "-V"],
        &["--strip", "--input", "--output", "--directory", "--reject-file", "--prefix", "--basename-prefix", "--suffix", "--fuzz"],
    );
    if let Some(&orig) = pos.first() {
        check_target(work_dir.as_deref(), orig, cx)?;
    }
    Ok(())
}

fn check_git(args: &[&str], dir: Option<&Path>, cx: &ToolCx) -> Result<(), String> {
    let mut work_dir = dir.map(Path::to_path_buf);
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "-C" {
            if let Some(&d) = args.get(i + 1) {
                work_dir = resolve_dir_change(&work_dir, d, cx);
            }
            i += 2;
            continue;
        }
        if matches!(a, "-c" | "--git-dir" | "--work-tree") {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let Some(&sub) = args.get(i) else {
        return Ok(());
    };
    let rest = &args[i + 1..];
    match sub {
        "rm" => {
            for target in positional_args(rest, &[], &[]) {
                check_target(work_dir.as_deref(), target, cx)?;
            }
        }
        "mv" => {
            check_move(rest, work_dir.as_deref(), cx)?;
        }
        "restore" => {
            for target in positional_args(rest, &["-s"], &["--source"]) {
                check_target(work_dir.as_deref(), target, cx)?;
            }
        }
        "checkout" => {
            if let Some(sep) = rest.iter().position(|&a| a == "--") {
                for target in &rest[sep + 1..] {
                    check_target(work_dir.as_deref(), target, cx)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_short_cluster(arg: &str) -> bool {
    arg.strip_prefix('-')
        .is_some_and(|flags| !flags.is_empty() && !flags.starts_with('-') && flags.bytes().all(|b| b.is_ascii_alphabetic()))
}

fn value(node: Node, source: &str) -> String {
    let text = node.utf8_text(source.as_bytes()).unwrap_or_default();
    let inner = |open: &str, close: &str| text.strip_prefix(open).and_then(|rest| rest.strip_suffix(close)).unwrap_or(text).to_owned();
    match node.kind() {
        "command_name" => node.named_child(0).map_or_else(|| text.to_owned(), |word| value(word, source)),
        "raw_string" => inner("'", "'"),
        "string" => unescape_double_quoted(&inner("\"", "\"")),
        "concatenation" => {
            let mut cursor = node.walk();
            node.children(&mut cursor).map(|part| value(part, source)).collect()
        }
        _ => text.to_owned(),
    }
}

fn unescape_double_quoted(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(next) = chars.next()
        {
            match next {
                '"' | '\\' => out.push(next),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn program(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    base.strip_suffix(".exe").map(str::to_owned).unwrap_or(base)
}

fn is_harmless_device(path: &str) -> bool {
    let norm = path.trim().trim_matches(['"', '\'']).replace('\\', "/").to_ascii_lowercase();
    if let Some(dev) = norm.strip_prefix("/dev/") {
        return matches!(dev, "null" | "zero" | "full" | "random" | "urandom" | "tty" | "stdin" | "stdout" | "stderr")
            || dev.strip_prefix("fd/").is_some_and(|fd| fd.bytes().all(|b| b.is_ascii_digit()));
    }
    matches!(norm.trim_end_matches(':'), "nul" | "con" | "prn" | "aux")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testing::Harness;

    #[test]
    fn owns_rejects_bare_cd_dynamic_cd_variable_targets_braces_eval_and_deep_nesting() {
        let mut h = Harness::new();
        h.owns = vec!["src/auth/**".into()];
        let cx = h.cx();

        // Allowed in-scope mutations after cd or static eval.
        assert!(check_command("cd src/auth && echo ok > inside.rs", &h.root, &cx).is_ok());
        assert!(check_command("eval 'echo ok > src/auth/a.rs'", &h.root, &cx).is_ok());
        assert!(check_command("eval -- 'rm src/auth/a.rs'", &h.root, &cx).is_ok());

        // Bypass regressions that MUST fail closed:
        for cmd in [
            "cd src/auth && cd && echo x > outside.txt",
            "cd src/auth && cd - && echo x > outside.txt",
            "cd src/auth && cd \"$D\" && echo x > inside.rs",
            "cd src/auth && echo x > \"$T\"",
            "cd src/auth && echo x > $T",
            "cd src/auth && echo x > `echo outside.txt`",
            "cd src/auth && echo x > $(echo outside.txt)",
            "rm src/auth/{a.rs,../billing/b.rs}",
            "eval 'echo x > src/billing/b.rs'",
            "eval -- 'rm src/billing/b.rs'",
            "eval \"$CMD\"",
            "bash -c \"bash -c \\\"echo x > src/billing/b.rs\\\"\"",
            "eval eval eval eval eval 'echo x > src/auth/a.rs'",
            "cd src/auth | echo x > outside.txt",
            "cd src/auth | cat; echo x > outside.txt",
            "f() { cd src/auth; }; echo x > outside.txt",
        ] {
            let err = check_command(cmd, &h.root, &cx).expect_err(&format!("command `{cmd}` must be rejected"));
            assert!(err.contains("Ownership boundary violation:"), "{cmd}: {err}");
        }
    }
}
