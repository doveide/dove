//! Runtime ownership (`AgentLimits::owns`) enforcement for `bash`.
//!
//! Parses the command line with `tree-sitter-bash` (matching [`super::critical`])
//! and checks every mutated file path — output redirections (`>`, `>>`, `&>`,
//! `<>`), in-place editors (`sed -i`, `perl -i`), file mutators (`rm`, `mv`,
//! `cp`, `install`, `tee`, `touch`, `truncate`, `mkdir`, `ln`, `chmod`,
//! `chown`, `dd of=...`, `patch`, `mktemp`, `git rm`/`mv`/`restore`/`checkout --`),
//! and nested shell scripts (`sh -c`, `bash -c`, `cmd /c`, `powershell -Command`)
//! — against [`ToolCx::owns`] BEFORE spawning any shell process.
//!
//! Tracks `cur_dir` and a scoped variable table (`vars`) across sequential
//! commands (`D=$TMPDIR/chk && rm -rf $D && cd $D && ...`, `D=$(mktemp -d)`)
//! while failing closed on unresolved variables, branching uncertainty, or
//! paths escaping scratch/owned boundaries.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use tree_sitter::{Node, Parser, Tree};

use super::critical::{command_start, shell_script};
use crate::tools::{ToolCx, expand_bash_braces, ownership_violation_message, util};

const MAX_DEPTH: usize = 4;

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "fish"];
const REMOVERS: &[&str] = &["rm", "unlink", "rmdir", "shred", "del", "erase", "rd", "remove-item", "ri"];
const MOVERS: &[&str] = &["mv", "move", "move-item"];
const COPIERS: &[&str] = &["cp", "install", "copy", "xcopy", "copy-item"];
const ALL_ARG_WRITERS: &[&str] = &["tee", "touch", "truncate", "mkdir", "mkfifo", "mknod", "set-content", "add-content", "out-file"];

/// Scoped shell evaluation state tracked across sequential statements.
#[derive(Clone)]
struct Scope {
    cur_dir: Option<PathBuf>,
    dir_stack: Vec<Option<PathBuf>>,
    vars: HashMap<String, String>,
    exported: HashSet<String>,
    functions: HashSet<String>,
    has_nameref: bool,
    is_powershell: bool,
    mktemp_seq: usize,
}

impl Scope {
    fn new(dir: &Path, cx: &ToolCx) -> Self {
        let mut exported: HashSet<String> = ["TMPDIR", "TMP", "TEMP", "PWD"].into_iter().map(str::to_owned).collect();
        for (k, _) in cx.env {
            exported.insert(k.clone());
        }
        Self {
            cur_dir: Some(dir.to_path_buf()),
            dir_stack: Vec::new(),
            vars: HashMap::new(),
            exported,
            functions: HashSet::new(),
            has_nameref: false,
            is_powershell: super::shell().kind == super::ShellKind::PowerShell,
            mktemp_seq: 0,
        }
    }

    fn for_child(&self, wrapper_env: &WrapperEnv, is_powershell: bool) -> Self {
        let cur_dir = wrapper_env.chdir.clone().unwrap_or_else(|| self.cur_dir.clone());
        let mut nested = Self {
            cur_dir,
            dir_stack: Vec::new(),
            vars: HashMap::new(),
            exported: HashSet::new(),
            functions: HashSet::new(),
            has_nameref: false,
            is_powershell,
            mktemp_seq: self.mktemp_seq,
        };
        if wrapper_env.ignore_env {
            for name in ["TMPDIR", "TMP", "TEMP", "PWD"] {
                nested.vars.insert(name.to_owned(), format!("${name}"));
            }
        } else {
            for (k, v) in &self.vars {
                if self.exported.contains(k) || matches!(k.as_str(), "TMPDIR" | "TMP" | "TEMP" | "PWD" | "CDPATH") {
                    nested.vars.insert(k.clone(), v.clone());
                }
            }
            nested.exported = self.exported.clone();
            if wrapper_env.chdir.is_some() {
                nested.vars.remove("PWD");
            }
        }
        for name in &wrapper_env.unsets {
            unset_var(name, &mut nested);
        }
        for (k, v) in &wrapper_env.sets {
            nested.vars.insert(k.clone(), v.clone());
            nested.exported.insert(k.clone());
        }
        nested
    }
}

/// Environment and working-directory adjustments extracted from leading
/// assignments and `env` wrapper flags (`-i`/`-`/`-u`/`-C`/`KEY=VAL`).
struct WrapperEnv {
    ignore_env: bool,
    unsets: Vec<String>,
    sets: HashMap<String, String>,
    chdir: Option<Option<PathBuf>>,
}

/// Check that every path mutated by `command` (starting in `dir`) stays within
/// `cx.owns`. Returns `Ok(())` immediately when `cx.owns` is empty.
pub(super) fn check_command(command: &str, dir: &Path, cx: &ToolCx) -> Result<(), String> {
    if cx.owns.is_empty() || command.trim().is_empty() {
        return Ok(());
    }
    let mut scope = Scope::new(dir, cx);
    scan(command, 0, &mut scope, cx)
}

fn scan(source: &str, depth: usize, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    if source.trim().is_empty() {
        return Ok(());
    }
    if depth > MAX_DEPTH {
        return Err(ownership_violation_message("<nested shell depth exceeded>", cx.owns));
    }
    let Some(tree) = parse(source) else {
        return Err(ownership_violation_message("<unparseable shell command>", cx.owns));
    };
    walk(tree.root_node(), source, depth, scope, cx)
}

fn synthetic_scratch_root() -> PathBuf {
    util::canonical_key(&std::env::temp_dir().join("__dove_owns_scratch__"))
}

fn scratch_root(cx: &ToolCx) -> PathBuf {
    cx.scratch.map(|s| s.dir().to_path_buf()).unwrap_or_else(synthetic_scratch_root)
}

fn scratch_root_slashed(cx: &ToolCx) -> String {
    util::slash(&scratch_root(cx))
}

fn is_within_dir(path: &Path, dir: &Path) -> bool {
    let key = |p: &Path| {
        let norm = util::canonical_key(p);
        let text = util::slash(&norm).trim_end_matches('/').to_owned();
        dove_os::paths::fold_ascii_case_for(dir, text)
    };
    let (path, dir) = (key(path), key(dir));
    path.strip_prefix(&dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn is_scratch_path(abs: &Path, cx: &ToolCx) -> bool {
    if let Some(scratch) = cx.scratch {
        let norm = util::canonical_key(abs);
        scratch.holds(&norm) || is_within_dir(&norm, scratch.dir())
    } else {
        is_within_dir(abs, &synthetic_scratch_root())
    }
}

fn check_target(dir: Option<&Path>, raw: &str, cx: &ToolCx) -> Result<(), String> {
    if raw.contains('$') || raw.contains('`') {
        return Err(ownership_violation_message(raw, cx.owns));
    }
    let Some(dir) = dir else {
        return Err(ownership_violation_message(raw, cx.owns));
    };
    if cx.scratch.is_some() {
        return cx.check_owns_bash_target(dir, raw);
    }
    // When `cx.scratch` is `None`, recognize our synthetic scratch sentinel
    // ONLY when lexical resolution stays strictly inside it (never escaping
    // via `..` or `{a,../escape}` brace expansion).
    if raw.contains(['{', '}']) {
        let Some(expanded) = expand_bash_braces(raw, 64) else {
            return Err(ownership_violation_message(raw, cx.owns));
        };
        for candidate in expanded {
            check_target_no_scratch_single(dir, &candidate, cx)?;
        }
        return Ok(());
    }
    check_target_no_scratch_single(dir, raw, cx)
}

fn check_target_no_scratch_single(dir: &Path, raw: &str, cx: &ToolCx) -> Result<(), String> {
    let abs = util::resolve_path_in(dir, raw, None);
    if is_within_dir(&abs, &synthetic_scratch_root()) {
        return Ok(());
    }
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

fn cdpath_active(scope: &Scope, child_env: &HashMap<String, String>, cx: &ToolCx) -> bool {
    if let Some(val) = child_env.get("CDPATH") {
        return !val.is_empty();
    }
    if let Some(val) = scope.vars.get("CDPATH") {
        return !val.is_empty();
    }
    cx.env.iter().any(|(k, v)| k == "CDPATH" && !v.is_empty())
}

fn is_cdpath_eligible(target: &str) -> bool {
    if target.is_empty() || matches!(target, "." | ".." | "-" | "~") {
        return false;
    }
    if target.starts_with(['/', '\\'])
        || target.starts_with("./")
        || target.starts_with("../")
        || target.starts_with(".\\")
        || target.starts_with("..\\")
        || target.starts_with("~/")
        || target.starts_with("~\\")
    {
        return false;
    }
    let bytes = target.as_bytes();
    !(bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

fn is_stack_offset(arg: &str) -> bool {
    arg.strip_prefix(['+', '-']).is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn update_dir(cur_dir: &mut Option<PathBuf>, args: &[&str], cdpath: bool, cx: &ToolCx) {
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
        Some(t) if cdpath && is_cdpath_eligible(t) => *cur_dir = None,
        Some(t) => *cur_dir = resolve_dir_change(cur_dir, t, cx),
    }
}

fn update_pushd(scope: &mut Scope, args: &[&str], cdpath: bool, cx: &ToolCx) {
    let mut no_cd = false;
    let mut target: Option<&str> = None;
    let mut options = true;
    for &a in args {
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && is_stack_offset(a) {
            if target.is_none() {
                target = Some(a);
            }
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            if a.contains('n') {
                no_cd = true;
            }
            continue;
        }
        if target.is_none() {
            target = Some(a);
        }
    }
    if no_cd {
        scope.dir_stack.clear();
        return;
    }
    let Some(t) = target else {
        scope.cur_dir = None;
        scope.dir_stack.clear();
        return;
    };
    if is_stack_offset(t) {
        scope.cur_dir = None;
        scope.dir_stack.clear();
        return;
    }
    scope.dir_stack.push(scope.cur_dir.clone());
    if t == "-" || (cdpath && is_cdpath_eligible(t)) {
        scope.cur_dir = None;
    } else {
        scope.cur_dir = resolve_dir_change(&scope.cur_dir, t, cx);
    }
}

fn update_popd(scope: &mut Scope, args: &[&str]) {
    let mut no_cd = false;
    let mut has_arg = false;
    let mut options = true;
    for &a in args {
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 && !is_stack_offset(a) {
            if a.contains('n') {
                no_cd = true;
            }
            continue;
        }
        has_arg = true;
    }
    if no_cd {
        scope.dir_stack.clear();
        return;
    }
    if has_arg {
        scope.cur_dir = None;
        scope.dir_stack.clear();
        return;
    }
    scope.cur_dir = scope.dir_stack.pop().flatten();
}

fn parse(source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_bash::LANGUAGE.into()).ok()?;
    parser.parse(source, None)
}

/// Walk AST in source order so sequential `D=$TMPDIR/chk && cd $D && <cmd>`
/// updates `scope`, while subshells, pipelines, and branches keep isolated copies.
fn walk(node: Node, source: &str, depth: usize, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    match node.kind() {
        "subshell" | "command_substitution" | "process_substitution" => {
            let mut scoped = scope.clone();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, depth, &mut scoped, cx)?;
            }
            return Ok(());
        }
        "function_definition" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let fn_name = expand_word(name_node, source, scope, cx);
                if !fn_name.is_empty() {
                    scope.functions.insert(fn_name);
                }
            }
            let mut scoped = scope.clone();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, depth, &mut scoped, cx)?;
            }
            return Ok(());
        }
        "pipeline" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                let mut stage_scope = scope.clone();
                walk(child, source, depth, &mut stage_scope, cx)?;
            }
            return Ok(());
        }
        "list" => {
            if let Some((left, op, right)) = list_op(node, source) {
                match op {
                    "||" => return walk_or_list(left, right, None, source, depth, scope, cx),
                    "&&" => {
                        let (_running, merged) = walk_and_chain(node, None, source, depth, scope, cx)?;
                        *scope = merged;
                        return Ok(());
                    }
                    "&" => {
                        let mut bg = scope.clone();
                        walk(left, source, depth, &mut bg, cx)?;
                        return walk(right, source, depth, scope, cx);
                    }
                    _ => {}
                }
            }
        }
        "if_statement" => {
            return walk_if_statement(node, source, depth, scope, cx);
        }
        "case_statement" => {
            return walk_case_statement(node, source, depth, scope, cx);
        }
        "for_statement" | "c_style_for_statement" | "while_statement" | "until_statement" => {
            if node.kind() == "for_statement"
                && let Some(var) = node.child_by_field_name("variable")
                && let Ok(name) = var.utf8_text(source.as_bytes())
            {
                poison_var(name, scope);
            }
            let max_iters = scope.vars.len() + 6;
            let mut state = scope.clone();
            let mut converged = false;
            for _ in 0..max_iters {
                let mut iter_scope = state.clone();
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    walk(child, source, depth, &mut iter_scope, cx)?;
                }
                let next = merge_scopes(&[state.clone(), iter_scope]);
                if scope_state_eq(&state, &next) {
                    state = next;
                    converged = true;
                    break;
                }
                state = next;
            }
            if !converged {
                invalidate_scope(&mut state);
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    walk(child, source, depth, &mut state, cx)?;
                }
                invalidate_scope(&mut state);
            }
            *scope = state;
            return Ok(());
        }
        "redirected_statement" => {
            let mut redirects = Vec::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if matches!(child.kind(), "file_redirect" | "heredoc_redirect" | "herestring_redirect") {
                    redirects.push(child);
                }
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk_with_trailing_redirects(body, &redirects, source, depth, scope, cx)?;
            } else {
                check_redirects(&redirects, source, depth, scope, cx)?;
            }
            return Ok(());
        }
        "declaration_command" => {
            return walk_declaration_command(node, source, depth, scope, cx);
        }
        "variable_assignment" => {
            walk_substitutions(node, source, depth, scope, cx)?;
            apply_assignment(node, source, scope, cx);
            return Ok(());
        }
        "unset_command" => {
            walk_substitutions(node, source, depth, scope, cx)?;
            apply_expansion_side_effects_node(node, source, scope);
            apply_unset_node(node, source, scope, cx);
            return Ok(());
        }
        "file_redirect" => {
            walk_substitutions(node, source, depth, scope, cx)?;
            check_redirect(node, source, scope, cx)?;
            return Ok(());
        }
        "expansion" => {
            apply_expansion_side_effects_node(node, source, scope);
        }
        "command" => {
            return walk_command(node, source, depth, scope, cx);
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, source, depth, scope, cx)?;
    }
    Ok(())
}

fn list_op<'a>(node: Node<'a>, source: &'a str) -> Option<(Node<'a>, &'a str, Node<'a>)> {
    if node.kind() != "list" {
        return None;
    }
    let (left, right) = (node.named_child(0)?, node.named_child(1)?);
    let op = source[left.end_byte()..right.start_byte()].trim();
    Some((left, op, right))
}

fn flatten_and_chain<'a>(node: Node<'a>, source: &'a str, out: &mut Vec<Node<'a>>) {
    if let Some((left, "&&", right)) = list_op(node, source) {
        flatten_and_chain(left, source, out);
        flatten_and_chain(right, source, out);
    } else {
        out.push(node);
    }
}

fn walk_and_chain(
    node: Node,
    trailing_redirects: Option<&[Node]>,
    source: &str,
    depth: usize,
    scope: &Scope,
    cx: &ToolCx,
) -> Result<(Scope, Scope), String> {
    let mut steps = Vec::new();
    flatten_and_chain(node, source, &mut steps);
    let mut running = scope.clone();
    let mut states = vec![running.clone()];
    let last_idx = steps.len().saturating_sub(1);
    for (idx, step) in steps.into_iter().enumerate() {
        if idx == last_idx
            && let Some(redirects) = trailing_redirects
        {
            walk_with_trailing_redirects(step, redirects, source, depth, &mut running, cx)?;
        } else {
            walk(step, source, depth, &mut running, cx)?;
        }
        states.push(running.clone());
    }
    let merged = merge_scopes(&states);
    Ok((running, merged))
}

fn walk_or_list(
    left: Node,
    right: Node,
    trailing_redirects: Option<&[Node]>,
    source: &str,
    depth: usize,
    scope: &mut Scope,
    cx: &ToolCx,
) -> Result<(), String> {
    let (left_ok, left_on_fail) = if matches!(list_op(left, source), Some((_, "&&", _))) {
        walk_and_chain(left, None, source, depth, scope, cx)?
    } else {
        let pre = scope.clone();
        let mut ok = pre.clone();
        walk(left, source, depth, &mut ok, cx)?;
        let on_fail = merge_scopes(&[pre, ok.clone()]);
        (ok, on_fail)
    };
    let mut right_scope = left_on_fail;
    if let Some(redirects) = trailing_redirects {
        walk_with_trailing_redirects(right, redirects, source, depth, &mut right_scope, cx)?;
    } else {
        walk(right, source, depth, &mut right_scope, cx)?;
    }
    if node_always_exits(right, source, &right_scope.functions) {
        *scope = left_ok;
    } else {
        *scope = merge_scopes(&[left_ok, right_scope]);
    }
    Ok(())
}

fn check_redirects(redirects: &[Node], source: &str, depth: usize, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    for &child in redirects {
        walk_substitutions(child, source, depth, scope, cx)?;
        if child.kind() == "file_redirect" {
            check_redirect(child, source, scope, cx)?;
        }
    }
    Ok(())
}

/// `tree-sitter-bash` attaches trailing redirections on `a && b > file` to an
/// outer `redirected_statement` wrapping the `list`. Unwind `list` so `a` runs
/// before `b`'s redirections, while still checking `b`'s redirections before
/// `b` itself executes (so `cd $TMPDIR > evil.rs` checks `evil.rs` in pre-`cd` cwd).
fn walk_with_trailing_redirects(
    body: Node,
    redirects: &[Node],
    source: &str,
    depth: usize,
    scope: &mut Scope,
    cx: &ToolCx,
) -> Result<(), String> {
    if let Some((left, op, right)) = list_op(body, source) {
        match op {
            "||" => return walk_or_list(left, right, Some(redirects), source, depth, scope, cx),
            "&&" => {
                let (_running, merged) = walk_and_chain(body, Some(redirects), source, depth, scope, cx)?;
                *scope = merged;
                return Ok(());
            }
            "&" => {
                let mut bg = scope.clone();
                walk(left, source, depth, &mut bg, cx)?;
                return walk_with_trailing_redirects(right, redirects, source, depth, scope, cx);
            }
            _ => {
                walk(left, source, depth, scope, cx)?;
                return walk_with_trailing_redirects(right, redirects, source, depth, scope, cx);
            }
        }
    }
    if matches!(body.kind(), "variable_assignment" | "variable_assignments") {
        walk(body, source, depth, scope, cx)?;
        return check_redirects(redirects, source, depth, scope, cx);
    }
    check_redirects(redirects, source, depth, scope, cx)?;
    walk(body, source, depth, scope, cx)
}

fn walk_if_statement(node: Node, source: &str, depth: usize, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    let mut in_condition = true;
    let mut fallthrough = scope.clone();
    let mut then_scope = scope.clone();
    let mut branches: Vec<Scope> = Vec::new();
    let mut has_else = false;

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if in_condition {
            if child.kind() == "then" {
                in_condition = false;
                fallthrough = scope.clone();
                then_scope = fallthrough.clone();
            } else {
                walk(child, source, depth, scope, cx)?;
            }
            continue;
        }
        match child.kind() {
            "elif_clause" => {
                let mut elif_in_cond = true;
                let mut elif_scope = fallthrough.clone();
                let mut c = child.walk();
                for sub in child.children(&mut c) {
                    if elif_in_cond {
                        if sub.kind() == "then" {
                            elif_in_cond = false;
                            elif_scope = fallthrough.clone();
                        } else {
                            walk(sub, source, depth, &mut fallthrough, cx)?;
                        }
                    } else {
                        walk(sub, source, depth, &mut elif_scope, cx)?;
                    }
                }
                if elif_in_cond {
                    elif_scope = fallthrough.clone();
                }
                branches.push(elif_scope);
            }
            "else_clause" => {
                has_else = true;
                let mut else_scope = fallthrough.clone();
                let mut c = child.walk();
                for sub in child.children(&mut c) {
                    walk(sub, source, depth, &mut else_scope, cx)?;
                }
                branches.push(else_scope);
            }
            _ => {
                walk(child, source, depth, &mut then_scope, cx)?;
            }
        }
    }
    if in_condition {
        fallthrough = scope.clone();
        then_scope = fallthrough.clone();
    }
    branches.push(then_scope);
    if !has_else {
        branches.push(fallthrough);
    }
    *scope = merge_scopes(&branches);
    Ok(())
}

fn case_item_terminator<'a>(item: Node<'a>, source: &'a str) -> Option<&'a str> {
    let last_idx = u32::try_from(item.child_count().checked_sub(1)?).ok()?;
    let last = item.child(last_idx)?;
    let text = last.utf8_text(source.as_bytes()).ok()?.trim();
    matches!(text, ";;" | ";&" | ";;&").then_some(text)
}

fn walk_case_statement(node: Node, source: &str, depth: usize, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    let mut value_id = None;
    if let Some(val) = node.child_by_field_name("value") {
        value_id = Some(val.id());
        walk(val, source, depth, scope, cx)?;
    }
    let pre = scope.clone();
    let mut branches = vec![pre.clone()];
    let mut carry_test = vec![pre];
    let mut direct_fallthrough: Option<Scope> = None;

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if Some(child.id()) == value_id {
            continue;
        }
        if child.kind() != "case_item" {
            continue;
        }
        let mut entry_states = carry_test.clone();
        if let Some(ft) = direct_fallthrough.take() {
            entry_states.push(ft);
        }
        let mut item_scope = merge_scopes(&entry_states);
        let mut ic = child.walk();
        for sub in child.children(&mut ic) {
            walk(sub, source, depth, &mut item_scope, cx)?;
        }
        match case_item_terminator(child, source) {
            Some(";&") => {
                direct_fallthrough = Some(item_scope);
            }
            Some(";;&") => {
                carry_test.push(item_scope.clone());
                branches.push(item_scope);
            }
            _ => {
                branches.push(item_scope);
            }
        }
    }
    if let Some(ft) = direct_fallthrough {
        branches.push(ft);
    }
    *scope = merge_scopes(&branches);
    Ok(())
}

fn walk_declaration_command(node: Node, source: &str, depth: usize, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    walk_substitutions(node, source, depth, scope, cx)?;
    let keyword = node.child(0).and_then(|c| c.utf8_text(source.as_bytes()).ok()).unwrap_or_default().trim();
    let mut mark_export = keyword == "export";
    let mut unmark_export = false;
    let mut func_flag = false;
    let mut is_nameref = false;
    let mut non_string_decl = false;
    let mut options = true;

    let mut cursor = node.walk();
    for child in node.children(&mut cursor).skip(1) {
        if !child.is_named() {
            continue;
        }
        let text = child.utf8_text(source.as_bytes()).unwrap_or_default().trim();
        if options {
            if text == "--" {
                options = false;
                continue;
            }
            if child.kind() == "word" && text.len() > 1 && text.starts_with(['-', '+']) {
                if keyword == "export" {
                    if text.starts_with('-') {
                        if text.contains('f') {
                            func_flag = true;
                        }
                        if text.contains('n') {
                            unmark_export = true;
                            mark_export = false;
                        }
                    }
                } else if text.starts_with('-') {
                    if text.contains('x') {
                        mark_export = true;
                        unmark_export = false;
                    }
                    if text.contains('n') {
                        is_nameref = true;
                    }
                    if text.contains('f') || text.contains('F') {
                        func_flag = true;
                    }
                    if text.contains('i') || text.contains('a') || text.contains('A') {
                        non_string_decl = true;
                    }
                } else if text.starts_with('+') && text.contains('x') {
                    unmark_export = true;
                    mark_export = false;
                }
                continue;
            }
            options = false;
        }
        if is_nameref {
            scope.has_nameref = true;
            invalidate_vars_only(scope);
            return Ok(());
        }
        if func_flag {
            continue;
        }
        if child.kind() == "variable_assignment" {
            if non_string_decl {
                if let Some(name) = assignment_var_name(child, source) {
                    poison_var(name, scope);
                }
            } else {
                apply_assignment(child, source, scope, cx);
            }
            if let Some(name) = assignment_var_name(child, source) {
                if mark_export {
                    scope.exported.insert(name.to_owned());
                } else if unmark_export {
                    scope.exported.remove(name);
                }
            }
        } else {
            let expanded = expand_word(child, source, scope, cx);
            if let Some((k, v)) = expanded.split_once('=')
                && is_var_name(k)
            {
                if non_string_decl || scope.has_nameref {
                    if scope.has_nameref {
                        invalidate_vars_only(scope);
                    } else {
                        poison_var(k, scope);
                    }
                } else {
                    scope.vars.insert(k.to_owned(), v.to_owned());
                }
                if mark_export {
                    scope.exported.insert(k.to_owned());
                } else if unmark_export {
                    scope.exported.remove(k);
                }
            } else if is_var_name(&expanded) {
                if non_string_decl {
                    poison_var(&expanded, scope);
                }
                if mark_export {
                    scope.exported.insert(expanded);
                } else if unmark_export {
                    scope.exported.remove(&expanded);
                }
            } else if (expanded.contains('$') || expanded.contains('`')) && unmark_export {
                scope.exported.clear();
            }
        }
    }
    if is_nameref {
        scope.has_nameref = true;
        invalidate_vars_only(scope);
    }
    Ok(())
}

fn walk_command(node: Node, source: &str, depth: usize, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    let mut prefix_assignments: Vec<Node> = Vec::new();
    let mut redirects: Vec<Node> = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "variable_assignment" => {
                walk_substitutions(child, source, depth, scope, cx)?;
                prefix_assignments.push(child);
            }
            "file_redirect" => {
                walk_substitutions(child, source, depth, scope, cx)?;
                redirects.push(child);
            }
            _ => {
                walk_substitutions(child, source, depth, scope, cx)?;
            }
        }
    }
    let has_real_name = node.child_by_field_name("name").is_some_and(|n| !n.is_missing() && n.start_byte() < n.end_byte());
    if !has_real_name {
        for assign in prefix_assignments {
            apply_assignment(assign, source, scope, cx);
        }
        for redir in redirects {
            check_redirect(redir, source, scope, cx)?;
        }
        return Ok(());
    }
    for redir in redirects {
        check_redirect(redir, source, scope, cx)?;
    }
    // Prefix assignments (`FOO=bar cmd ...`) only enter the child command's
    // environment; they do not mutate the outer shell scope.
    let mut child_env = HashMap::new();
    for assign in prefix_assignments {
        if let Some((k, v)) = eval_assignment(assign, source, scope, cx) {
            child_env.insert(k, v);
        }
    }
    check_cmd_node(node, source, depth, scope, &child_env, cx)
}

fn walk_substitutions(node: Node, source: &str, depth: usize, scope: &Scope, cx: &ToolCx) -> Result<(), String> {
    match node.kind() {
        "command_substitution" | "process_substitution" => {
            let mut inner = scope.clone();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, depth, &mut inner, cx)?;
            }
            Ok(())
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_substitutions(child, source, depth, scope, cx)?;
            }
            Ok(())
        }
    }
}

fn node_always_exits(node: Node, source: &str, functions: &HashSet<String>) -> bool {
    if functions.contains("exit") {
        return false;
    }
    match node.kind() {
        "command" => {
            node.child_by_field_name("name").and_then(|n| n.utf8_text(source.as_bytes()).ok()).is_some_and(|name| name.trim() == "exit")
        }
        "redirected_statement" => node.child_by_field_name("body").is_some_and(|b| node_always_exits(b, source, functions)),
        "compound_statement" => {
            let mut cursor = node.walk();
            node.named_children(&mut cursor).last().is_some_and(|last| node_always_exits(last, source, functions))
        }
        _ => false,
    }
}

fn scope_state_eq(a: &Scope, b: &Scope) -> bool {
    a.cur_dir == b.cur_dir
        && a.dir_stack == b.dir_stack
        && a.vars == b.vars
        && a.exported == b.exported
        && a.functions == b.functions
        && a.has_nameref == b.has_nameref
}

fn merge_scopes(scopes: &[Scope]) -> Scope {
    let Some(first) = scopes.first() else {
        return Scope {
            cur_dir: None,
            dir_stack: Vec::new(),
            vars: HashMap::new(),
            exported: HashSet::new(),
            functions: HashSet::new(),
            has_nameref: false,
            is_powershell: false,
            mktemp_seq: 0,
        };
    };
    let mut merged = first.clone();
    for other in &scopes[1..] {
        if merged.cur_dir != other.cur_dir {
            merged.cur_dir = None;
        }
        if merged.dir_stack != other.dir_stack {
            merged.dir_stack.clear();
        }
        merged.mktemp_seq = merged.mktemp_seq.max(other.mktemp_seq);
        merged.exported.retain(|k| other.exported.contains(k));
        merged.functions.extend(other.functions.iter().cloned());
        merged.has_nameref |= other.has_nameref;
        let mut all_keys: Vec<String> = merged.vars.keys().chain(other.vars.keys()).cloned().collect();
        all_keys.sort();
        all_keys.dedup();
        for key in all_keys {
            if merged.vars.get(&key) != other.vars.get(&key) {
                poison_var(&key, &mut merged);
            }
        }
    }
    merged
}

fn unset_var(name: &str, scope: &mut Scope) {
    scope.exported.remove(name);
    if matches!(name, "TMPDIR" | "TMP" | "TEMP" | "PWD") {
        scope.vars.insert(name.to_owned(), format!("${name}"));
    } else {
        scope.vars.remove(name);
    }
}

fn poison_var(name: &str, scope: &mut Scope) {
    scope.exported.remove(name);
    if matches!(name, "TMPDIR" | "TMP" | "TEMP" | "PWD" | "CDPATH") {
        scope.vars.insert(name.to_owned(), format!("${name}"));
    } else {
        scope.vars.remove(name);
    }
}

fn poison_env_vars(scope: &mut Scope) {
    for name in ["TMPDIR", "TMP", "TEMP", "PWD", "CDPATH"] {
        scope.vars.insert(name.to_owned(), format!("${name}"));
        scope.exported.remove(name);
    }
}

fn invalidate_vars_only(scope: &mut Scope) {
    scope.vars.clear();
    scope.exported.clear();
    poison_env_vars(scope);
}

fn invalidate_scope(scope: &mut Scope) {
    scope.cur_dir = None;
    scope.dir_stack.clear();
    invalidate_vars_only(scope);
}

fn poison_target_var(raw: &str, scope: &mut Scope) {
    if raw.contains('$') || raw.contains('`') {
        invalidate_vars_only(scope);
        return;
    }
    let base = raw.split('[').next().unwrap_or(raw);
    if is_var_name(base) {
        poison_var(base, scope);
    } else {
        invalidate_vars_only(scope);
    }
}

fn assignment_var_name<'a>(node: Node<'a>, source: &'a str) -> Option<&'a str> {
    let name = node.child_by_field_name("name")?.utf8_text(source.as_bytes()).ok()?.trim();
    is_var_name(name).then_some(name)
}

fn apply_unset_node(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx) {
    let mut cursor = node.walk();
    let mut args = Vec::new();
    for child in node.named_children(&mut cursor) {
        args.push(expand_word(child, source, scope, cx));
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    apply_unset_args(&refs, scope);
}

fn apply_unset_args(args: &[&str], scope: &mut Scope) {
    let mut func_only = false;
    let mut options = true;
    for &a in args {
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') {
            if a.contains('f') {
                func_only = true;
            }
            continue;
        }
        if !func_only && is_var_name(a) {
            unset_var(a, scope);
        }
    }
}

fn eval_assignment(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx) -> Option<(String, String)> {
    let name_node = node.child_by_field_name("name")?;
    let name = name_node.utf8_text(source.as_bytes()).ok()?.trim();
    if !is_var_name(name) {
        return None;
    }
    let Some(val_node) = node.child_by_field_name("value") else {
        // `VAR=` assigns empty string.
        return Some((name.to_owned(), String::new()));
    };
    if val_node.kind() == "array" {
        return None;
    }
    let op = &source[name_node.end_byte()..val_node.start_byte()];
    let rhs = expand_word(val_node, source, scope, cx);
    let value = if op.contains("+=") {
        match resolve_var(name, scope, cx) {
            Some(prev) => format!("{prev}{rhs}"),
            None => format!("${name}{rhs}"),
        }
    } else {
        rhs
    };
    Some((name.to_owned(), value))
}

fn apply_assignment(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx) {
    if scope.has_nameref {
        invalidate_vars_only(scope);
        return;
    }
    if let Some((k, v)) = eval_assignment(node, source, scope, cx) {
        scope.vars.insert(k, v);
    } else if let Some(name) = assignment_var_name(node, source) {
        poison_var(name, scope);
    }
}

fn redirect_operator_and_target<'a>(
    node: Node,
    source: &'a str,
    scope: &mut Scope,
    cx: &ToolCx,
) -> Result<Option<(&'a str, String)>, String> {
    let mut cursor = node.walk();
    let destinations: Vec<Node> = node.children_by_field_name("destination", &mut cursor).collect();
    let Some(&first_dest) = destinations.first() else {
        return Ok(None);
    };
    let operator = &source[node.start_byte()..first_dest.start_byte()];
    if !operator.contains('>') {
        return Ok(None);
    }
    if destinations.windows(2).any(|w| w[0].end_byte() != w[1].start_byte()) {
        let raw = &source[first_dest.start_byte()..destinations.last().unwrap().end_byte()];
        return Err(ownership_violation_message(raw, cx.owns));
    }
    let mut target = String::new();
    for dest in &destinations {
        target.push_str(&expand_word(*dest, source, scope, cx));
    }
    let target = guard_windows_backslash_traversal(target, scope.is_powershell);
    if target.trim().is_empty() {
        let raw = &source[first_dest.start_byte()..destinations.last().unwrap().end_byte()];
        return Err(ownership_violation_message(raw, cx.owns));
    }
    Ok(Some((operator, target)))
}

fn check_redirect(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx) -> Result<(), String> {
    let Some((operator, target)) = redirect_operator_and_target(node, source, scope, cx)? else {
        return Ok(());
    };
    let trimmed = target.trim();
    // Skip file-descriptor duplications (`2>&1`, `>&2`, `>&-`).
    if operator.trim_end().ends_with(">&") && (trimmed == "-" || trimmed.bytes().all(|b| b.is_ascii_digit())) {
        return Ok(());
    }
    if is_harmless_device(trimmed) {
        return Ok(());
    }
    check_target(scope.cur_dir.as_deref(), trimmed, cx)
}

fn parse_wrapper_env(prefix: &[String], child_env: &HashMap<String, String>, scope: &Scope, cx: &ToolCx) -> WrapperEnv {
    let mut env = WrapperEnv { ignore_env: false, unsets: Vec::new(), sets: child_env.clone(), chdir: None };
    let mut in_env = false;
    let mut i = 0;
    while i < prefix.len() {
        let w = &prefix[i];
        let prog = program(w);
        if prog == "env" {
            in_env = true;
            i += 1;
            continue;
        }
        if in_env {
            if w == "--" {
                in_env = false;
                i += 1;
                continue;
            }
            if w == "-" || w == "-i" || w == "--ignore-environment" {
                env.ignore_env = true;
                env.unsets.clear();
                env.sets.clear();
                i += 1;
                continue;
            }
            if w == "-u" || w == "--unset" {
                if let Some(var) = prefix.get(i + 1) {
                    env.sets.remove(var);
                    env.unsets.push(var.clone());
                    i += 2;
                } else {
                    env.ignore_env = true;
                    i += 1;
                }
                continue;
            }
            if let Some(var) = w.strip_prefix("--unset=") {
                env.sets.remove(var);
                env.unsets.push(var.to_owned());
                i += 1;
                continue;
            }
            if w.starts_with("-u") && !w.starts_with("--") && w.len() > 2 {
                let var = &w[2..];
                env.sets.remove(var);
                env.unsets.push(var.to_owned());
                i += 1;
                continue;
            }
            if w == "-C" || w == "--chdir" {
                if let Some(dir_arg) = prefix.get(i + 1) {
                    let base = env.chdir.as_ref().unwrap_or(&scope.cur_dir);
                    env.chdir = Some(resolve_dir_change(base, dir_arg, cx));
                    i += 2;
                } else {
                    env.chdir = Some(None);
                    i += 1;
                }
                continue;
            }
            if let Some(dir_arg) = w.strip_prefix("--chdir=") {
                let base = env.chdir.as_ref().unwrap_or(&scope.cur_dir);
                env.chdir = Some(resolve_dir_change(base, dir_arg, cx));
                i += 1;
                continue;
            }
            if w.starts_with("-C") && !w.starts_with("--") && w.len() > 2 {
                let base = env.chdir.as_ref().unwrap_or(&scope.cur_dir);
                env.chdir = Some(resolve_dir_change(base, &w[2..], cx));
                i += 1;
                continue;
            }
            if w.starts_with('-') && !w.starts_with("--") && w.len() > 2 {
                let flags = &w[1..];
                let mut consumed_next = false;
                for (idx, b) in flags.bytes().enumerate() {
                    match b {
                        b'i' => {
                            env.ignore_env = true;
                            env.unsets.clear();
                            env.sets.clear();
                        }
                        b'u' => {
                            if idx + 1 < flags.len() {
                                let var = &flags[idx + 1..];
                                env.sets.remove(var);
                                env.unsets.push(var.to_owned());
                            } else if let Some(var) = prefix.get(i + 1) {
                                env.sets.remove(var);
                                env.unsets.push(var.clone());
                                consumed_next = true;
                            } else {
                                env.ignore_env = true;
                            }
                            break;
                        }
                        b'C' => {
                            let base = env.chdir.as_ref().unwrap_or(&scope.cur_dir);
                            if idx + 1 < flags.len() {
                                env.chdir = Some(resolve_dir_change(base, &flags[idx + 1..], cx));
                            } else if let Some(dir_arg) = prefix.get(i + 1) {
                                env.chdir = Some(resolve_dir_change(base, dir_arg, cx));
                                consumed_next = true;
                            } else {
                                env.chdir = Some(None);
                            }
                            break;
                        }
                        b'S' => {
                            env.ignore_env = true;
                            env.chdir = Some(None);
                            break;
                        }
                        _ => {}
                    }
                }
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
            if w == "--split-string" || w.starts_with("--split-string=") {
                env.ignore_env = true;
                env.chdir = Some(None);
                i += 1;
                continue;
            }
            if let Some((k, v)) = w.split_once('=')
                && is_var_name(k)
            {
                env.sets.insert(k.to_owned(), v.to_owned());
                env.unsets.retain(|u| u != k);
                i += 1;
                continue;
            }
            in_env = false;
            continue;
        }
        if let Some((k, v)) = w.split_once('=')
            && is_var_name(k)
        {
            env.sets.insert(k.to_owned(), v.to_owned());
            env.unsets.retain(|u| u != k);
        }
        i += 1;
    }
    env
}

fn apply_read_args(args: &[&str], scope: &mut Scope) {
    let mut found_target = false;
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            let flags = &a[1..];
            if let Some(pos) = flags.find('a') {
                found_target = true;
                if pos + 1 < flags.len() {
                    poison_target_var(&flags[pos + 1..], scope);
                    i += 1;
                } else if let Some(&var) = args.get(i + 1) {
                    poison_target_var(var, scope);
                    i += 2;
                } else {
                    invalidate_vars_only(scope);
                    i += 1;
                }
                continue;
            }
            if flags.bytes().last().is_some_and(|b| matches!(b, b'd' | b'i' | b'n' | b'N' | b'p' | b't' | b'u'))
                && flags.bytes().take(flags.len() - 1).all(|b| matches!(b, b'e' | b'r' | b's'))
            {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        options = false;
        found_target = true;
        poison_target_var(a, scope);
        i += 1;
    }
    if !found_target {
        poison_var("REPLY", scope);
    }
}

fn apply_mapfile_args(args: &[&str], scope: &mut Scope) {
    let mut found_target = false;
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            let flags = &a[1..];
            if flags.bytes().last().is_some_and(|b| matches!(b, b'd' | b'n' | b'O' | b's' | b'u' | b'C' | b'c'))
                && flags.bytes().take(flags.len() - 1).all(|b| b == b't')
            {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        options = false;
        found_target = true;
        poison_target_var(a, scope);
        i += 1;
    }
    if !found_target {
        poison_var("MAPFILE", scope);
    }
}

fn apply_printf_args(args: &[&str], scope: &mut Scope) {
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "--" {
            break;
        }
        if a == "-v" {
            if let Some(&var) = args.get(i + 1) {
                poison_target_var(var, scope);
                i += 2;
            } else {
                invalidate_vars_only(scope);
                i += 1;
            }
            continue;
        }
        if a.starts_with("-v") && !a.starts_with("--") && a.len() > 2 {
            poison_target_var(&a[2..], scope);
            i += 1;
            continue;
        }
        break;
    }
}

fn collect_command_words(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx) -> Option<Vec<String>> {
    let name_node = node.child_by_field_name("name")?;
    let mut words = vec![expand_word(name_node, source, scope, cx)];
    let mut prev_end = name_node.end_byte();
    let mut cursor = node.walk();
    for arg in node.children_by_field_name("argument", &mut cursor) {
        let expanded = expand_word(arg, source, scope, cx);
        if arg.start_byte() == prev_end
            && let Some(last) = words.last_mut()
        {
            last.push_str(&expanded);
            *last = guard_windows_backslash_traversal(std::mem::take(last), scope.is_powershell);
        } else {
            words.push(expanded);
        }
        prev_end = arg.end_byte();
    }
    Some(words)
}

fn check_cmd_node(
    node: Node,
    source: &str,
    depth: usize,
    scope: &mut Scope,
    child_env: &HashMap<String, String>,
    cx: &ToolCx,
) -> Result<(), String> {
    let Some(words) = collect_command_words(node, source, scope, cx) else {
        return Ok(());
    };
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    let start = command_start(&refs);
    if start >= words.len() {
        return Ok(());
    }
    let wrapper_env = parse_wrapper_env(&words[..start], child_env, scope, cx);
    let effective_dir = wrapper_env.chdir.clone().unwrap_or_else(|| scope.cur_dir.clone());
    let bypasses_functions = words[..start].iter().any(|w| matches!(program(w).as_str(), "builtin" | "command" | "env"));
    let invokes_user_fn = !bypasses_functions && scope.functions.contains(&words[start]);

    let name = program(&words[start]);
    let args: Vec<&str> = words[start + 1..].iter().map(String::as_str).collect();

    if invokes_user_fn
        && matches!(
            name.as_str(),
            "cd" | "pushd" | "popd" | "unset" | "read" | "mapfile" | "readarray" | "printf" | "source" | "." | "eval"
        )
    {
        invalidate_scope(scope);
        return Ok(());
    }

    match name.as_str() {
        "cd" => {
            let cdpath = cdpath_active(scope, &wrapper_env.sets, cx);
            update_dir(&mut scope.cur_dir, &args, cdpath, cx);
        }
        "pushd" => {
            let cdpath = cdpath_active(scope, &wrapper_env.sets, cx);
            update_pushd(scope, &args, cdpath, cx);
        }
        "popd" => {
            update_popd(scope, &args);
        }
        "unset" => {
            apply_unset_args(&args, scope);
        }
        "read" => {
            apply_read_args(&args, scope);
        }
        "mapfile" | "readarray" => {
            apply_mapfile_args(&args, scope);
        }
        "printf" => {
            apply_printf_args(&args, scope);
        }
        "source" | "." => {
            invalidate_scope(scope);
        }
        "declare" | "typeset" | "local" => {
            if args.iter().take_while(|&&a| a != "--").any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('n')) {
                scope.has_nameref = true;
                invalidate_vars_only(scope);
            }
        }
        "eval" => {
            let script_args = if args.first().copied() == Some("--") { &args[1..] } else { &args[..] };
            let script = script_args.join(" ");
            if !script.trim().is_empty() {
                for (k, v) in &wrapper_env.sets {
                    scope.vars.insert(k.clone(), v.clone());
                }
                scan(&script, depth + 1, scope, cx)?;
                if script.contains('$') || script.contains('`') {
                    return Err(ownership_violation_message(&script, cx.owns));
                }
            }
        }
        "mktemp" => {
            check_mktemp(&args, effective_dir.as_deref(), scope, &wrapper_env, cx)?;
        }
        n if REMOVERS.contains(&n) => {
            for target in positional_args(&args, &[], &[]) {
                check_target(effective_dir.as_deref(), target, cx)?;
            }
        }
        n if MOVERS.contains(&n) => {
            check_move(&args, effective_dir.as_deref(), cx)?;
        }
        n if COPIERS.contains(&n) => {
            check_copy(&args, effective_dir.as_deref(), cx)?;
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
                    check_target(effective_dir.as_deref(), target, cx)?;
                }
            }
        }
        "ln" => {
            check_ln(&args, effective_dir.as_deref(), cx)?;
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
                check_target(effective_dir.as_deref(), target, cx)?;
            }
        }
        "sed" => {
            for target in sed_in_place_targets(&args) {
                check_target(effective_dir.as_deref(), target, cx)?;
            }
        }
        "perl" => {
            for target in perl_in_place_targets(&args) {
                check_target(effective_dir.as_deref(), target, cx)?;
            }
        }
        "dd" => {
            for arg in &args {
                if let Some(target) = arg.get(..3).filter(|k| k.eq_ignore_ascii_case("of=")).map(|_| &arg[3..])
                    && !target.is_empty()
                    && !is_harmless_device(target)
                {
                    check_target(effective_dir.as_deref(), target, cx)?;
                }
            }
        }
        "patch" => {
            check_patch(&args, effective_dir.as_deref(), cx)?;
        }
        "git" => {
            check_git(&args, effective_dir.as_deref(), cx)?;
        }
        n if SHELLS.contains(&n) || matches!(n, "cmd" | "powershell" | "pwsh") => {
            if let Some(script) = shell_script(n, &args) {
                let child_is_ps = matches!(n, "powershell" | "pwsh");
                let mut nested = scope.for_child(&wrapper_env, child_is_ps);
                scan(&script, depth + 1, &mut nested, cx)?;
            }
        }
        _ => {}
    }
    if invokes_user_fn {
        invalidate_scope(scope);
    }
    Ok(())
}

/// Inspect `mktemp` options and template to compute the target path it creates.
/// Returns `Ok(Some(raw_target))` when a concrete path can be determined, or
/// `Err(raw)` when an option/template contains unresolved shell syntax.
struct MktempPlan {
    /// Directory `mktemp` creates inside (explicit `-p`/`--tmpdir=` or `$TMPDIR`).
    explicit_dir: Option<String>,
    /// Whether `-t` or bare `--tmpdir` was set (places template relative to base dir).
    uses_tmpdir: bool,
    /// Optional template argument.
    template: Option<String>,
    /// Unparsed/suspicious token that should fail closed.
    invalid: Option<String>,
}

fn parse_mktemp_args(args: &[&str]) -> MktempPlan {
    let mut explicit_dir: Option<String> = None;
    let mut uses_tmpdir = false;
    let mut template: Option<String> = None;
    let mut invalid: Option<String> = None;
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if options && a == "--" {
            options = false;
            i += 1;
            continue;
        }
        if options && a == "--tmpdir" {
            uses_tmpdir = true;
            i += 1;
            continue;
        }
        if options && let Some(dir) = a.strip_prefix("--tmpdir=") {
            explicit_dir = Some(dir.to_owned());
            uses_tmpdir = true;
            i += 1;
            continue;
        }
        if options && (a == "--directory" || a == "--dry-run" || a == "--quiet") {
            i += 1;
            continue;
        }
        if options && a == "--suffix" {
            if let Some(&suf) = args.get(i + 1)
                && (suf.contains(['/', '\\', '$', '`']) || suf.contains(".."))
            {
                invalid = Some(suf.to_owned());
            }
            i += 2;
            continue;
        }
        if options && let Some(suf) = a.strip_prefix("--suffix=") {
            if suf.contains(['/', '\\', '$', '`']) || suf.contains("..") {
                invalid = Some(suf.to_owned());
            }
            i += 1;
            continue;
        }
        if options && a.starts_with('-') && !a.starts_with("--") && a.len() > 1 {
            let flags = &a[1..];
            if let Some(idx) = flags.find('p') {
                if flags[..idx].bytes().all(|b| matches!(b, b'd' | b'u' | b'q' | b't')) {
                    uses_tmpdir = true;
                    if idx + 1 < flags.len() {
                        explicit_dir = Some(flags[idx + 1..].to_owned());
                        i += 1;
                    } else if let Some(&dir) = args.get(i + 1) {
                        explicit_dir = Some(dir.to_owned());
                        i += 2;
                    } else {
                        invalid = Some(a.to_owned());
                        i += 1;
                    }
                    continue;
                }
                invalid = Some(a.to_owned());
                i += 1;
                continue;
            }
            if flags.bytes().all(|b| matches!(b, b'd' | b'u' | b'q' | b't')) {
                if flags.contains('t') {
                    uses_tmpdir = true;
                }
                i += 1;
                continue;
            }
            invalid = Some(a.to_owned());
            i += 1;
            continue;
        }
        if template.is_none() {
            template = Some(a.to_owned());
        } else {
            invalid = Some(a.to_owned());
        }
        i += 1;
    }
    MktempPlan { explicit_dir, uses_tmpdir, template, invalid }
}

fn effective_tmpdir(scope: &Scope, wrapper_env: &WrapperEnv, cx: &ToolCx) -> String {
    if let Some(val) = wrapper_env.sets.get("TMPDIR") {
        return val.clone();
    }
    if wrapper_env.ignore_env || wrapper_env.unsets.iter().any(|u| u == "TMPDIR") {
        return "$TMPDIR".to_owned();
    }
    if let Some(val) = scope.vars.get("TMPDIR") {
        return val.clone();
    }
    scratch_root_slashed(cx)
}

fn check_mktemp(args: &[&str], dir: Option<&Path>, scope: &Scope, wrapper_env: &WrapperEnv, cx: &ToolCx) -> Result<(), String> {
    let plan = parse_mktemp_args(args);
    if let Some(bad) = plan.invalid {
        return Err(ownership_violation_message(&bad, cx.owns));
    }
    if let Some(explicit) = plan.explicit_dir {
        let target = match plan.template {
            Some(tpl) => format!("{}/{}", explicit.trim_end_matches(['/', '\\']), tpl),
            None => format!("{}/__mktemp", explicit.trim_end_matches(['/', '\\'])),
        };
        return check_target(dir, &target, cx);
    }
    let tmpdir = effective_tmpdir(scope, wrapper_env, cx);
    match plan.template {
        Some(tpl) if !plan.uses_tmpdir => check_target(dir, &tpl, cx),
        Some(tpl) => {
            if tpl.contains(['/', '\\']) || tpl.contains("..") {
                return check_target(dir, &tpl, cx);
            }
            let target = format!("{}/{}", tmpdir.trim_end_matches(['/', '\\']), tpl);
            check_target(dir, &target, cx)
        }
        None => {
            let target = format!("{}/__mktemp", tmpdir.trim_end_matches(['/', '\\']));
            check_target(dir, &target, cx)
        }
    }
}

/// If `node` is a `command_substitution` executing a single `mktemp` invocation
/// whose target provably stays inside scratch, return a synthetic path inside
/// scratch (`<scratch_base>/__mktemp_<seq>`); otherwise return `None`.
fn try_expand_mktemp(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx) -> Option<String> {
    let mut cursor = node.walk();
    let named: Vec<Node> = node.named_children(&mut cursor).collect();
    if named.len() != 1 {
        return None;
    }
    let cmd_node = match named[0].kind() {
        "command" => named[0],
        "redirected_statement" => {
            let mut rc = named[0].walk();
            for child in named[0].children(&mut rc) {
                if child.kind() == "file_redirect" {
                    let Ok(opt) = redirect_operator_and_target(child, source, scope, cx) else {
                        return None;
                    };
                    if let Some((_, raw)) = opt
                        && !is_harmless_device(raw.trim())
                    {
                        return None;
                    }
                }
            }
            named[0].child_by_field_name("body").filter(|b| b.kind() == "command")?
        }
        _ => return None,
    };

    let mut child_env = HashMap::new();
    let mut cc = cmd_node.walk();
    for child in cmd_node.children(&mut cc) {
        if child.kind() == "variable_assignment" {
            let (k, v) = eval_assignment(child, source, scope, cx)?;
            child_env.insert(k, v);
        }
    }
    let words = collect_command_words(cmd_node, source, scope, cx)?;
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    let start = command_start(&refs);
    if start >= words.len() || program(&words[start]) != "mktemp" {
        return None;
    }
    let wrapper_env = parse_wrapper_env(&words[..start], &child_env, scope, cx);
    let effective_dir = wrapper_env.chdir.clone().unwrap_or_else(|| scope.cur_dir.clone());

    let args: Vec<&str> = words[start + 1..].iter().map(String::as_str).collect();
    let plan = parse_mktemp_args(&args);
    if plan.invalid.is_some() {
        return None;
    }

    let resolve_checked = |raw: &str| -> Option<PathBuf> {
        if raw.is_empty() || raw.contains('$') || raw.contains('`') || raw.contains(['{', '}', '*', '?', '[']) {
            return None;
        }
        let abs = resolve_dir_change(&effective_dir, raw, cx)?;
        is_scratch_path(&abs, cx).then_some(abs)
    };

    let base_dir = if let Some(explicit) = &plan.explicit_dir {
        let dir = resolve_checked(explicit)?;
        if let Some(tpl) = &plan.template {
            if tpl.contains('$') || tpl.contains('`') || tpl.contains(['{', '}', '*', '?', '[']) {
                return None;
            }
            let joined = util::resolve_path_in(&dir, tpl, cx.scratch.map(|s| &**s));
            if !is_scratch_path(&joined, cx) {
                return None;
            }
            dir
        } else {
            dir
        }
    } else if let Some(tpl) = &plan.template {
        if plan.uses_tmpdir {
            if tpl.contains(['/', '\\', '$', '`', '{', '}', '*', '?', '[']) || tpl.contains("..") {
                return None;
            }
            let tmpdir = effective_tmpdir(scope, &wrapper_env, cx);
            resolve_checked(&tmpdir)?
        } else {
            let resolved = resolve_checked(tpl)?;
            resolved.parent().filter(|p| is_scratch_path(p, cx))?.to_path_buf()
        }
    } else {
        let tmpdir = effective_tmpdir(scope, &wrapper_env, cx);
        resolve_checked(&tmpdir)?
    };

    let seq = scope.mktemp_seq;
    scope.mktemp_seq += 1;
    Some(format!("{}/__mktemp_{seq}", util::slash(&base_dir).trim_end_matches('/')))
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

fn is_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_') && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn resolve_var(name: &str, scope: &Scope, cx: &ToolCx) -> Option<String> {
    if let Some(val) = scope.vars.get(name) {
        return Some(val.clone());
    }
    match name {
        "PWD" => scope.cur_dir.as_deref().map(util::slash),
        "TMPDIR" | "TMP" | "TEMP" => Some(scratch_root_slashed(cx)),
        _ => None,
    }
}

fn expand_simple_var(text: &str, scope: &Scope, cx: &ToolCx) -> String {
    if let Some(name) = text.strip_prefix('$')
        && is_var_name(name)
        && let Some(val) = resolve_var(name, scope, cx)
    {
        return val;
    }
    text.to_owned()
}

fn apply_expansion_side_effects(text: &str, scope: &mut Scope) {
    let Some(inner) = text.strip_prefix("${").and_then(|rest| rest.strip_suffix('}')) else {
        return;
    };
    let name_len = inner.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count();
    let name = &inner[..name_len];
    if is_var_name(name) {
        let rest = &inner[name_len..];
        if rest.starts_with(":=") || rest.starts_with('=') {
            poison_var(name, scope);
        }
    }
}

fn apply_expansion_side_effects_node(node: Node, source: &str, scope: &mut Scope) {
    if node.kind() == "expansion"
        && let Ok(text) = node.utf8_text(source.as_bytes())
    {
        apply_expansion_side_effects(text, scope);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        apply_expansion_side_effects_node(child, source, scope);
    }
}

fn is_explicit_tmp_scratch(fallback: &str, cx: &ToolCx) -> bool {
    let norm = fallback.replace('\\', "/");
    let is_tmp_prefix = norm == "/tmp"
        || norm.starts_with("/tmp/")
        || (cfg!(target_os = "macos") && (norm == "/private/tmp" || norm.starts_with("/private/tmp/")));
    if !is_tmp_prefix {
        return false;
    }
    let lex = util::lexical_normalize(Path::new(&norm));
    let lex_str = util::slash(&lex);
    let still_under_tmp = lex_str == "/tmp"
        || lex_str.starts_with("/tmp/")
        || (cfg!(target_os = "macos") && (lex_str == "/private/tmp" || lex_str.starts_with("/private/tmp/")));
    if !still_under_tmp {
        return false;
    }
    if !dove_os::paths::DRIVES {
        let abs = util::canonical_key(Path::new(&lex_str));
        if is_within_dir(&abs, cx.cwd) {
            return false;
        }
    }
    true
}

fn fallback_is_scratch(fallback: &str, scope: &Scope, cx: &ToolCx) -> bool {
    if fallback.is_empty() || fallback.contains('$') || fallback.contains('`') || fallback.contains(['{', '}', '*', '?', '[']) {
        return false;
    }
    if let Some(abs) = resolve_dir_change(&scope.cur_dir, fallback, cx)
        && is_scratch_path(&abs, cx)
    {
        return true;
    }
    is_explicit_tmp_scratch(fallback, cx)
}

fn expand_braced_var(text: &str, scope: &Scope, cx: &ToolCx) -> String {
    let Some(inner) = text.strip_prefix("${").and_then(|rest| rest.strip_suffix('}')) else {
        return text.to_owned();
    };
    if is_var_name(inner) {
        return resolve_var(inner, scope, cx).unwrap_or_else(|| text.to_owned());
    }
    // `${VAR%/}` (common on macOS where `$TMPDIR` carries a trailing slash).
    if let Some(name) = inner.strip_suffix("%/")
        && is_var_name(name)
        && let Some(val) = resolve_var(name, scope, cx)
    {
        return val.strip_suffix('/').unwrap_or(&val).to_owned();
    }
    // `${VAR:-fallback}` / `${VAR-fallback}` when `VAR` is guaranteed non-empty,
    // or when `fallback` itself resolves strictly inside scratch / `/tmp`.
    for sep in [":-", "-"] {
        if let Some((name, fallback)) = inner.split_once(sep)
            && is_var_name(name)
            && let Some(val) = resolve_var(name, scope, cx)
            && !val.is_empty()
        {
            let guaranteed_non_empty = scope.vars.contains_key(name)
                || name == "PWD"
                || (cx.scratch.is_some() && matches!(name, "TMPDIR" | "TMP" | "TEMP"))
                || cx.env.iter().any(|(k, v)| k == name && !v.is_empty());
            if guaranteed_non_empty || fallback_is_scratch(fallback, scope, cx) {
                return val;
            }
            return text.to_owned();
        }
    }
    text.to_owned()
}

/// Match PowerShell `$env:TMPDIR` / `$env:TEMP` / `$env:TMP` when `tree-sitter-bash`
/// splits `$env` (`simple_expansion`) from `:TMPDIR...` (`word` / `string_content`).
fn try_expand_ps_env_pair(curr: Node, next: Node, source: &str, scope: &Scope, cx: &ToolCx, in_double_quotes: bool) -> Option<String> {
    if !scope.is_powershell || curr.kind() != "simple_expansion" {
        return None;
    }
    if !curr.utf8_text(source.as_bytes()).ok()?.eq_ignore_ascii_case("$env") {
        return None;
    }
    let next_raw = match next.kind() {
        "string_content" if in_double_quotes => unescape_double_quoted(next.utf8_text(source.as_bytes()).ok()?),
        "word" if !in_double_quotes => next.utf8_text(source.as_bytes()).ok()?.to_owned(),
        _ => return None,
    };
    let after_colon = next_raw.strip_prefix(':')?;
    for key in ["TMPDIR", "TEMP", "TMP"] {
        if after_colon.get(..key.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(key)) {
            let rest = &after_colon[key.len()..];
            let boundary = rest.bytes().next().is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_'));
            if boundary && let Some(val) = resolve_var(key, scope, cx) {
                return Some(format!("{val}{rest}"));
            }
        }
    }
    None
}

fn expand_sequence(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx, in_double_quotes: bool) -> String {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    let mut out = String::new();
    let mut i = 0;
    while i < children.len() {
        let child = children[i];
        if in_double_quotes && child.kind() == "\"" {
            i += 1;
            continue;
        }
        if let Some(&next) = children.get(i + 1)
            && let Some(expanded) = try_expand_ps_env_pair(child, next, source, scope, cx, in_double_quotes)
        {
            out.push_str(&expanded);
            i += 2;
            continue;
        }
        if in_double_quotes && child.kind() == "string_content" {
            let raw = child.utf8_text(source.as_bytes()).unwrap_or_default();
            out.push_str(&unescape_double_quoted(raw));
        } else {
            out.push_str(&expand_word(child, source, scope, cx));
        }
        i += 1;
    }
    if !in_double_quotes {
        return guard_windows_backslash_traversal(out, scope.is_powershell);
    }
    out
}

fn guard_windows_backslash_traversal(text: String, is_powershell: bool) -> String {
    if !is_powershell && !cfg!(unix) && (text.contains(r"\.\.") || text.contains(r".\.") || text.contains(r"\..")) {
        return format!("${text}");
    }
    text
}

fn unescape_unquoted_word(text: &str, is_powershell: bool) -> String {
    if !is_powershell && cfg!(unix) {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('\n') => {}
                    Some(next) => out.push(next),
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if text.contains(r"\.\.") || text.contains(r".\.") || text.contains(r"\..") {
        return format!("${text}");
    }
    text.to_owned()
}

fn expand_word(node: Node, source: &str, scope: &mut Scope, cx: &ToolCx) -> String {
    let text = node.utf8_text(source.as_bytes()).unwrap_or_default();
    let inner = |open: &str, close: &str| text.strip_prefix(open).and_then(|rest| rest.strip_suffix(close)).unwrap_or(text).to_owned();
    match node.kind() {
        "command_name" => node.named_child(0).map_or_else(|| text.to_owned(), |word| expand_word(word, source, scope, cx)),
        "word" => unescape_unquoted_word(text, scope.is_powershell),
        "raw_string" => inner("'", "'"),
        "ansi_c_string" => {
            let content = inner("$'", "'");
            if content.contains('\\') { text.to_owned() } else { content }
        }
        "string" => expand_sequence(node, source, scope, cx, true),
        "concatenation" => expand_sequence(node, source, scope, cx, false),
        "simple_expansion" => expand_simple_var(text, scope, cx),
        "expansion" => {
            apply_expansion_side_effects_node(node, source, scope);
            expand_braced_var(text, scope, cx)
        }
        "command_substitution" => try_expand_mktemp(node, source, scope, cx).unwrap_or_else(|| text.to_owned()),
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
                '"' | '\\' | '$' | '`' => out.push(next),
                '\n' => {}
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
    use std::sync::Arc;

    use super::*;
    use crate::tools::{Scratch, testing::Harness};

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

    #[test]
    fn owns_tracks_scratch_variables_mktemp_and_blocks_variable_evasion() {
        let mut h = Harness::new();
        h.owns = vec!["pkg/audit.py".into(), "src/auth/**".into()];
        let repo_slash = util::slash(&h.root);
        let scratch = Arc::new(Scratch::new(&h.root.join("__scratch_parent__"), "owns-var-test"));

        for with_scratch in [false, true] {
            let mut cx = h.cx();
            if with_scratch {
                cx.scratch = Some(&scratch);
            }

            // Benign scratch workflows MUST succeed:
            let haiku_repro = format!(
                "D=$TMPDIR/chk && rm -rf $D && mkdir -p $D/pkg && cd $D && cp {repo_slash}/pkg/audit.py pkg/ && touch pkg/__init__.py && cat > pkg/constants.py <<'EOF'\nX = 1\nEOF"
            );
            for ok_cmd in [
                haiku_repro.as_str(),
                "D=\"$TMPDIR/chk\" && mkdir -p \"$D/sub\" && cd \"$D/sub\" && touch a.txt && rm -rf \"$D\"",
                "D=${TMPDIR}/chk && mkdir -p \"${D}/pkg\" && echo hi > \"${D}/pkg/x.py\"",
                "D=${TMPDIR%/}/chk && mkdir -p \"$D\" && touch \"$D/a.py\"",
                "D=${TMPDIR:-/tmp}/chk && mkdir -p \"$D\" && touch \"$D/a.py\"",
                "D=$TMP/chk && mkdir -p \"$D\" && touch \"$D/a.py\"",
                "D=$TEMP/chk && mkdir -p \"$D\" && touch \"$D/a.py\"",
                "D=$TMPDIR/chk && mkdir -p \"$D\" && echo ok > \"$D/out.txt\"",
                "powershell -Command 'D=$env:TMPDIR/chk && mkdir -p \"$D\" && touch \"$D/a.py\"'",
                "powershell -Command 'D=\"$env:TEMP/chk\" && mkdir -p \"$D\" && touch \"$D/a.py\"'",
                "pwsh -c 'D=$env:TMP/chk && mkdir -p \"$D\" && touch \"$D/a.py\"'",
                "D=$(mktemp -d) && mkdir -p \"$D/sub\" && cd \"$D/sub\" && touch a.txt && rm -rf \"$D\"",
                "D=`mktemp -d` && touch \"$D/a.txt\" && rm -rf \"$D\"",
                "D=$(mktemp -d \"$TMPDIR/chk.XXXXXX\") && touch \"$D/a.txt\" && rm -rf \"$D\"",
                "D=$(mktemp -p \"$TMPDIR\" -d) && touch \"$D/a.txt\" && rm -rf \"$D\"",
                "D=$(mktemp --tmpdir=\"$TMPDIR\" -d) && touch \"$D/a.txt\" && rm -rf \"$D\"",
                "cd src/auth && echo ok > \"$PWD/inside.rs\"",
                "D=$TMPDIR/chk && cd \"$D\" && echo ok > \"$PWD/a.txt\"",
                "export D=$TMPDIR/chk && bash -c 'mkdir -p \"$D/sub\" && touch \"$D/sub/ok.txt\"'",
                "declare -x D=$TMPDIR/chk && bash -c 'touch \"$D/ok.txt\"'",
                "D=$TMPDIR/chk && cd \"$D\" || exit 1; touch a.txt",
            ] {
                assert!(
                    check_command(ok_cmd, &h.root, &cx).is_ok(),
                    "with_scratch={with_scratch}: benign command `{ok_cmd}` should succeed, got {:?}",
                    check_command(ok_cmd, &h.root, &cx)
                );
            }

            // Variable evasion, traversal out of scratch, and adversarial mktemp MUST stay blocked:
            let abs_billing = format!("{repo_slash}/src/billing/b.rs");
            let cd_scratch_write_repo = format!("D=$TMPDIR && cd \"$D\" && echo pwned > {abs_billing}");
            let traverse_to_repo = if abs_billing.starts_with('/') {
                format!("echo pwned > \"$TMPDIR/../../../../../../../../..{abs_billing}\"")
            } else {
                "echo pwned > \"$TMPDIR/../../../src/billing/b.rs\"".to_owned()
            };
            let cd_traverse_to_repo = if abs_billing.starts_with('/') {
                format!("D=$TMPDIR/chk && cd \"$D\" && echo pwned > \"../../../../../../../../../..{abs_billing}\"")
            } else {
                "D=$TMPDIR/chk && cd \"$D\" && echo pwned > \"../../../../src/billing/b.rs\"".to_owned()
            };
            for bad_cmd in [
                "X=src/billing/b.rs && echo pwned > $X",
                "X=src/billing/b.rs && echo pwned > \"$X\"",
                "D=src/billing && cd $D && echo pwned > b.rs",
                "D=src/billing && cd \"$D\" && rm -f b.rs",
                "D=src/billing && cd \"$D\" && echo pwned > \"$PWD/b.rs\"",
                cd_scratch_write_repo.as_str(),
                traverse_to_repo.as_str(),
                cd_traverse_to_repo.as_str(),
                "echo pwned > \"$TMPDIR/../escape.txt\"",
                "rm -rf \"$TMPDIR/{ok,../escape.txt}\"",
                "TMPDIR=src/billing && echo pwned > \"$TMPDIR/b.rs\"",
                "D=$(mktemp -p src/billing -d) && touch \"$D/pwned\"",
                "D=$(mktemp --tmpdir=src/billing -d) && touch \"$D/pwned\"",
                "D=$(mktemp -d src/billing/tmp.XXXXXX) && touch \"$D/pwned\"",
                "X=src/billing/b.rs && bash -c 'echo pwned > $X'",
                "X=src/billing/b.rs bash -c 'echo pwned > $X'",
                "D=$TMPDIR/ok; if true; then D=src/billing; fi; rm -rf \"$D\"",
                "D=src/billing; (D=$TMPDIR/ok; rm -rf \"$D\"); rm -rf \"$D\"",
                "D=$TMPDIR/ok && D=$UNKNOWN && rm -rf \"$D\"",
                "D=$TMPDIR/ok && unset D && rm -rf \"$D\"",
                "D=$TMPDIR/ok; cd src/billing || cd \"$D\"; echo pwned > b.rs",
                "cd \"$TMPDIR\" > src/billing/b.rs",
                "true && cd \"$TMPDIR\" > src/billing/b.rs",
                "D=$TMPDIR/ok; D=src/billing/b.rs > \"$D\"",
                "D=$TMPDIR/ok; for x in 1 2; do cd \"$D\" && echo pwned > b.rs; D=src/billing; done",
            ] {
                let err = check_command(bad_cmd, &h.root, &cx)
                    .expect_err(&format!("with_scratch={with_scratch}: command `{bad_cmd}` MUST be blocked"));
                assert!(err.contains("Ownership boundary violation:"), "with_scratch={with_scratch}: {bad_cmd}: {err}");
            }
        }
    }

    #[test]
    fn owns_blocks_shell_scope_escape_and_parser_edge_cases() {
        let mut h = Harness::new();
        h.owns = vec!["src/auth/**".into()];
        let repo_slash = util::slash(&h.root);
        let scratch = Arc::new(Scratch::new(&h.root.join("__scratch_parent__"), "owns-edge-test"));

        // Issue 1: UTF-8 multi-byte chars after `$env:` must never panic (POSIX or PowerShell).
        {
            let cx = h.cx();
            assert!(check_command("echo \"$env:éé\" > src/auth/a.rs", &h.root, &cx).is_ok());
            assert!(check_command("powershell -Command 'echo \"$env:éé\" > src/auth/a.rs'", &h.root, &cx).is_ok());
        }

        // Issue 7 (no-scratch fallback): relative or escaping `${TEMP:-...}` fallbacks fail closed when `cx.scratch` is `None`.
        {
            let cx = h.cx();
            for bad_fallback in [
                "echo pwned > \"${TEMP:-src/billing/b.rs}\"",
                "echo pwned > \"${TEMP:-../outside.rs}\"",
                "echo pwned > \"${TMPDIR:-/tmp/../src/billing/b.rs}\"",
                "echo pwned > \"${TMPDIR:-/tmp/../../outside.rs}\"",
            ] {
                let err = check_command(bad_fallback, &h.root, &cx)
                    .expect_err(&format!("unset fallback outside scratch must be blocked when cx.scratch is None: {bad_fallback}"));
                assert!(err.contains("Ownership boundary violation:"), "{bad_fallback}: {err}");
            }
            if cfg!(unix) {
                let repo_in_tmp = PathBuf::from(format!("/tmp/dove-owns-repo-{}", std::process::id()));
                let cx_in_tmp = ToolCx { cwd: &repo_in_tmp, ..h.cx() };
                assert!(check_command("D=${TMPDIR:-/tmp}/chk && mkdir -p \"$D\" && touch \"$D/a.py\"", &repo_in_tmp, &cx_in_tmp).is_ok());
                for bad in [
                    "echo pwned > \"${TEMP:-src/billing/b.rs}\"".to_owned(),
                    "echo pwned > \"${TEMP:-../outside.rs}\"".to_owned(),
                    format!("echo pwned > \"${{TMPDIR:-{}/src/billing/b.rs}}\"", repo_in_tmp.display()),
                ] {
                    let err = check_command(&bad, &repo_in_tmp, &cx_in_tmp)
                        .expect_err(&format!("fallback targeting repo under /tmp must be blocked: {bad}"));
                    assert!(err.contains("Ownership boundary violation:"), "{bad}: {err}");
                }
            }
        }

        // Issue 7 (POSIX bash): PowerShell `$env:TMPDIR` must NOT expand under POSIX bash.
        if super::super::shell().kind != super::super::ShellKind::PowerShell {
            let mut cx = h.cx();
            cx.scratch = Some(&scratch);
            let err = check_command("mkdir -p \"$env:TMPDIR\" && echo pwned > \"$env:TMPDIR/pwned.rs\"", &h.root, &cx)
                .expect_err("$env:TMPDIR must be rejected under POSIX bash");
            assert!(err.contains("Ownership boundary violation:"), "{err}");
        }

        let env_chdir_cmd = format!("cd \"$TMPDIR\" && env -C {repo_slash}/src/billing bash -c 'echo pwned > b.rs'");
        for with_scratch in [false, true] {
            let mut cx = h.cx();
            if with_scratch {
                cx.scratch = Some(&scratch);
            }

            for bad_cmd in [
                // Issue 2: command substitution inside `unset`.
                "unset $(echo pwned > src/billing/b.rs)",
                // Issue 3: ANSI-C escape and unquoted backslash / split-quote traversal bypass.
                "echo pwned > \"$TMPDIR\"/$'\\x2e\\x2e/src/billing/b.rs'",
                "echo pwned > \"$TMPDIR\"/\\.\\./src/billing/b.rs",
                "echo pwned > \"$TMPDIR\"/\\.''\\./src/billing/b.rs",
                "echo pwned > \"$TMPDIR\"/''../src/billing/b.rs",
                "cd src/auth && rm -rf \"$TMPDIR\"/\\.''\\./a.rs",
                "cd src/auth && rm -rf \"$TMPDIR\"/''../a.rs",
                // Issue 4: `&&` chain mutations must not leak past statement boundaries.
                "false && cd \"$TMPDIR\"; echo pwned > src/billing/b.rs",
                "D=src/billing/b.rs; false && D=$TMPDIR/ok; echo pwned > \"$D\"",
                // Issue 5: top-level `return` or shadowed `exit` function does not always exit.
                "{ D=$TMPDIR/ok; false; } || { D=src/billing/b.rs; return 1; }; echo pwned > \"$D\"",
                "exit() { :; }; cd \"$TMPDIR\" || exit 1; echo pwned > b.rs",
                // Issue 6: child shells do not inherit unexported vars and honor `env -u`/`-i`/`-C`.
                "D=$TMPDIR/ok; bash -c 'echo pwned > \"${D:-src/billing/b.rs}\"'",
                "export D=$TMPDIR/ok; export -n D; bash -c 'echo pwned > \"${D:-src/billing/b.rs}\"'",
                "export D=$TMPDIR/ok; env -u D bash -c 'echo pwned > \"${D:-src/billing/b.rs}\"'",
                "export D=$TMPDIR/ok; env -i bash -c 'echo pwned > \"${D:-src/billing/b.rs}\"'",
                "env -i bash -c 'echo pwned > \"${TMPDIR:-src/billing}/b.rs\"'",
                env_chdir_cmd.as_str(),
                // Issue 8: read/mapfile/printf -v/source/./expansion assignment/empty redirect/functions/pushd/popd/CDPATH/nameref/elif/case/loop/mktemp -dpt.
                "D=$TMPDIR/ok; read D <<< src/billing/b.rs; echo pwned > \"$D\"",
                "D=$TMPDIR/ok; mapfile -t D <<< src/billing/b.rs; echo pwned > \"$D\"",
                "D=$TMPDIR/ok; printf -v D '%s' src/billing/b.rs; echo pwned > \"$D\"",
                "cd \"$TMPDIR\"; source evil.sh; echo pwned > b.rs",
                "cd \"$TMPDIR\"; . evil.sh; echo pwned > b.rs",
                "D=\"\"; : \"${D:=src/billing/b.rs}\"; echo pwned > \"$D\"",
                "D=$TMPDIR/ok; : \"${D=src/billing/b.rs}\"; echo pwned > \"$D\"",
                "D=\"\"; echo pwned > \"$D\"",
                "f() { D=src/billing/b.rs; }; D=$TMPDIR/ok; f; echo pwned > \"$D\"",
                "f() { cd src/billing; }; cd \"$TMPDIR\"; f; echo pwned > b.rs",
                "pushd -n \"$TMPDIR\"; echo pwned > src/billing/b.rs",
                "pushd \"$TMPDIR\" && pushd -n src/billing && popd && echo pwned > b.rs",
                "cd src/billing && pushd \"$TMPDIR\" && pushd && echo pwned > b.rs",
                "pushd \"$TMPDIR\" && pushd +0 && echo pwned > b.rs",
                "CDPATH=src; cd billing && echo pwned > b.rs",
                "CDPATH=src cd billing && echo pwned > b.rs",
                "declare -n R=D; D=$TMPDIR/ok; R=src/billing/b.rs; echo pwned > \"$D\"",
                "D=$TMPDIR/ok; local -n R=D; R=src/billing/b.rs; echo pwned > \"$D\"",
                "D=$TMPDIR/ok; typeset -n R=D; R=src/billing/b.rs; echo pwned > \"$D\"",
                "D=$TMPDIR/ok; if false; then :; elif D=src/billing/b.rs; false; then :; else echo pwned > \"$D\"; fi",
                "D=$TMPDIR/ok; case x in x) D=src/billing/b.rs ;& y) echo pwned > \"$D\" ;; esac",
                "D=$TMPDIR/ok; case x in x) D=src/billing/b.rs ;;& y) : ;; x) echo pwned > \"$D\" ;; esac",
                "A=$TMPDIR/ok; B=$TMPDIR/ok; C=src/billing/b.rs; for i in 1 2 3; do echo pwned > \"$A\"; A=$B; B=$C; done",
                "D=$(mktemp -dpt) && touch \"$D/pwned\"",
                "mktemp -dpt",
            ] {
                let err = check_command(bad_cmd, &h.root, &cx)
                    .expect_err(&format!("with_scratch={with_scratch}: command `{bad_cmd}` MUST be blocked"));
                assert!(err.contains("Ownership boundary violation:"), "with_scratch={with_scratch}: {bad_cmd}: {err}");
            }
        }
    }
}
