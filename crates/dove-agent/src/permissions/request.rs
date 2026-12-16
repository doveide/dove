//! A call that asks permission, read for its card (sheet "Agent asks
//! permission · every kind of request"): what kind of action it is, what it
//! names, what it would do ("Only reads your files", "Doesn't use the
//! internet", "Runs code from the internet when it installs"), what it
//! would change (an edit's lines, the files a delete removes, what a push
//! sends) and a safer way to run it when there is one.

use std::path::{Path, PathBuf};

use dove_agent_model::{FactMark, McpCard, PermissionRequest, PushInfo, RequestFact, RequestKind};
use serde_json::{Map, Value};

use super::{Category, command_category, deletes_a_file, is_local_url, program, rules, segments, shell_command, words};
use crate::{
    mcp::{server_title, tool_words},
    tools::Tier,
};

/// The most lines of an edit a card shows.
const DIFF_LINES: usize = 8;
/// The most files of a delete a card lists.
const FILES: usize = 12;

/// Describe a call of `tool` with `args` (tier `tier`) working in `cwd`;
/// `why` is what the agent wrote just before it.
pub fn describe(tool: &str, args: &Value, tier: Tier, cwd: Option<&Path>, why: Option<String>) -> PermissionRequest {
    let project = cwd.and_then(|cwd| cwd.file_name()).map(|name| name.to_string_lossy().into_owned());
    let mut request = if let Some(line) = shell_command(tool, args) {
        command(line, cwd)
    } else if tool.starts_with("mcp__") {
        mcp(tool, args, tier)
    } else {
        match tool {
            "edit" | "write" => edit(tool, args, cwd, project.as_deref()),
            "web" => web(args),
            "browser" => browser(args),
            "computer" => computer(args),
            _ => PermissionRequest { kind: RequestKind::Other, subject: tool.to_owned(), ..Default::default() },
        }
    };
    request.why = why.map(|why| why.trim().to_owned()).filter(|why| !why.is_empty());
    request.project = project;
    request
}

fn fact(mark: FactMark, text: impl Into<String>) -> RequestFact {
    RequestFact { mark, text: text.into() }
}

/// What the agent wrote before its call, made a card's quote: its last
/// paragraph, at most two sentences.
pub fn why_from(text: &str) -> Option<String> {
    let paragraph = text.trim().rsplit("\n\n").next()?.trim();
    let paragraph = paragraph.trim_start_matches(['-', '*', '#', ' ']).replace('\n', " ");
    if paragraph.is_empty() {
        return None;
    }
    let mut end = paragraph.len();
    let mut sentences = 0;
    for (at, c) in paragraph.char_indices() {
        if matches!(c, '.' | '!' | '?') && paragraph[at + 1..].starts_with(' ') {
            sentences += 1;
            if sentences == 2 {
                end = at + 1;
                break;
            }
        }
    }
    let mut why = paragraph[..end].trim().to_owned();
    if why.chars().count() > 240 {
        why = why.chars().take(239).collect::<String>() + "…";
    }
    Some(why)
}

/// How sure an action is to ask: the one a line's card is about.
fn weight(category: Category) -> u8 {
    match category {
        Category::Publish => 5,
        Category::Delete => 4,
        Category::Internet => 3,
        Category::Edit => 2,
        Category::McpChange
        | Category::McpRead
        | Category::BinaryChange
        | Category::BinaryEmulate
        | Category::BinaryDebug
        | Category::BinaryLibraries
        | Category::BinaryWrite
        | Category::Run => 1,
    }
}

fn command(line: &str, cwd: Option<&Path>) -> PermissionRequest {
    let parts: Vec<(Vec<String>, Category)> = segments(line)
        .iter()
        .filter_map(|segment| {
            let words = words(segment);
            let category = command_category(&words)?;
            Some((words, category))
        })
        .collect();
    let subject = line.trim().to_owned();
    let main = parts.iter().max_by_key(|(_, category)| weight(*category));
    let online = parts.iter().any(|(_, category)| matches!(category, Category::Internet | Category::Publish));
    let Some((words, category)) = main else {
        return PermissionRequest { kind: RequestKind::Run, subject, ..Default::default() };
    };
    match category {
        Category::Publish => push(line, &parts, cwd),
        Category::Delete => {
            let files: Vec<String> = operands(words).into_iter().take(FILES).collect();
            PermissionRequest {
                kind: RequestKind::Delete,
                subject,
                facts: vec![fact(FactMark::Warn, format!("Deleted for good: a command doesn't use {}", dove_os::trash::NAME))],
                files,
                ..Default::default()
            }
        }
        Category::Internet if installs(words) => install(line, words, subject),
        Category::Internet => {
            let urls = rules::urls(words);
            match urls.first() {
                // "GET <url>" names the whole of a lone download; a line
                // that does more shows as it is.
                Some(url) if rules::only_reads(words) && segments(line).len() == 1 => PermissionRequest {
                    kind: RequestKind::Internet,
                    subject: format!("GET {url}"),
                    facts: vec![
                        fact(FactMark::Check, "Only reads the page"),
                        fact(FactMark::Lock, "Sends the address, nothing from your code"),
                    ],
                    ..Default::default()
                },
                Some(url) => PermissionRequest {
                    kind: RequestKind::Internet,
                    subject,
                    facts: vec![fact(FactMark::Warn, format!("Sends data to {}", rules::host(url).unwrap_or_else(|| url.clone())))],
                    ..Default::default()
                },
                None => PermissionRequest {
                    kind: RequestKind::Internet,
                    subject,
                    facts: vec![fact(FactMark::Online, "Uses the internet")],
                    ..Default::default()
                },
            }
        }
        _ => {
            let mut facts = Vec::new();
            if parts.iter().all(|(words, category)| *category == Category::Run && only_builds(words)) {
                facts.push(fact(FactMark::Check, "Only reads your files"));
            }
            if parts.iter().any(|(words, _)| release(words)) {
                facts.push(fact(FactMark::Clock, "Builds in release mode"));
            }
            if !online {
                facts.push(fact(FactMark::Offline, "Doesn't use the internet"));
            }
            PermissionRequest { kind: RequestKind::Run, subject, facts, ..Default::default() }
        }
    }
}

/// The program's name and its words after options that wrap it
/// (`sudo`, `env X=1`).
fn command_words(words: &[String]) -> (String, Vec<String>) {
    let at = words
        .iter()
        .position(|word| {
            let wrapper = matches!(program(word).as_str(), "sudo" | "env" | "time" | "nohup" | "command" | "exec" | "doas");
            !(wrapper || (word.contains('=') && !word.starts_with('-')))
        })
        .unwrap_or(0);
    let name = words.get(at).map(|word| program(word)).unwrap_or_default();
    (name, words.iter().skip(at + 1).map(|word| word.to_lowercase()).collect())
}

/// The words of a command that aren't options.
fn operands(words: &[String]) -> Vec<String> {
    let at = words.iter().position(|word| !(word.contains('=') && !word.starts_with('-'))).unwrap_or(0);
    words.iter().skip(at + 1).filter(|word| !word.starts_with('-')).cloned().collect()
}

/// Whether a command installs packages.
fn installs(words: &[String]) -> bool {
    let (name, args) = command_words(words);
    let first = args.iter().find(|arg| !arg.starts_with('-')).map(String::as_str);
    match name.as_str() {
        "npm" | "pnpm" | "bun" | "yarn" => matches!(first, Some("install" | "i" | "add" | "ci")) || (name == "yarn" && first.is_none()),
        "pip" | "pip3" | "cargo" | "gem" | "go" | "brew" | "winget" | "choco" | "scoop" | "apt" | "apt-get" | "dnf" | "yum" => {
            first == Some("install")
        }
        "python" | "python3" | "py" => {
            args.windows(2).any(|pair| pair[0] == "-m" && pair[1] == "pip") && args.iter().any(|arg| arg == "install")
        }
        "uv" | "poetry" => matches!(first, Some("add" | "pip")),
        _ => false,
    }
}

/// An install: in red, what it runs and fetches, and the same install
/// without its scripts where the tool can.
fn install(line: &str, words: &[String], subject: String) -> PermissionRequest {
    let (name, args) = command_words(words);
    let packages: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).skip(1).collect();
    let mut facts = Vec::new();
    let node = matches!(name.as_str(), "npm" | "pnpm" | "bun" | "yarn");
    let scripts = match name.as_str() {
        _ if node => !args.iter().any(|arg| arg == "--ignore-scripts"),
        "pip" | "pip3" | "python" | "python3" | "py" | "uv" | "poetry" => !args.iter().any(|arg| arg.starts_with("--only-binary")),
        "cargo" | "gem" | "go" => true,
        _ => false,
    };
    if scripts {
        facts.push(fact(FactMark::Warn, "Runs code from the internet when it installs"));
    }
    facts.push(fact(
        FactMark::Download,
        match packages.as_slice() {
            [] => "Downloads what the project lists, from the internet".to_owned(),
            [one] => format!("Downloads {one} and what it needs"),
            more => format!("Downloads {} packages and what they need", more.len()),
        },
    ));
    let safer = (node && scripts).then(|| with_flag(line, words, "--ignore-scripts"));
    PermissionRequest { kind: RequestKind::Install, subject, facts, safer, ..Default::default() }
}

/// `line` with `flag` added to the simple command `words` came from.
fn with_flag(line: &str, words: &[String], flag: &str) -> String {
    let segment = segments(line).into_iter().find(|segment| super::words(segment) == words);
    match segment {
        Some(segment) if line.contains(&segment) => line.replacen(&segment, &format!("{segment} {flag}"), 1),
        _ => format!("{} {flag}", line.trim()),
    }
}

/// Builds, tests and checks that only write their own output.
fn only_builds(words: &[String]) -> bool {
    let (name, args) = command_words(words);
    let first = args.iter().find(|arg| !arg.starts_with('-')).map(String::as_str);
    match name.as_str() {
        "cargo" => {
            matches!(first, Some("check" | "build" | "b" | "test" | "t" | "bench" | "clippy" | "doc" | "tree" | "metadata" | "nextest"))
        }
        "git" => matches!(first, Some("status" | "diff" | "log" | "show" | "blame" | "branch" | "rev-parse")),
        "go" => matches!(first, Some("build" | "test" | "vet")),
        "dotnet" => matches!(first, Some("build" | "test")),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(first, Some("test" | "t"))
                || (first == Some("run")
                    && args.iter().any(|arg| matches!(arg.as_str(), "test" | "lint" | "build" | "check" | "typecheck")))
        }
        "pytest" | "tsc" | "eslint" | "mypy" | "ruff" | "ls" | "dir" | "cat" | "type" | "head" | "tail" | "wc" | "grep" | "rg" | "tree" => {
            true
        }
        _ => false,
    }
}

/// A release build (`cargo bench`, `--release`).
fn release(words: &[String]) -> bool {
    let (name, args) = command_words(words);
    (name == "cargo" && args.iter().find(|arg| !arg.starts_with('-')).is_some_and(|first| first == "bench"))
        || args.iter().any(|arg| arg == "--release" || arg == "-r" && name == "cargo")
}

/// A push or publish: what it sends, as git tells it.
fn push(line: &str, parts: &[(Vec<String>, Category)], cwd: Option<&Path>) -> PermissionRequest {
    let mut facts = vec![fact(FactMark::Outside, "Sends changes off your computer")];
    let git_push = parts.iter().find(|(words, _)| {
        let (name, args) = command_words(words);
        name == "git" && args.iter().any(|arg| arg == "push")
    });
    let pull_request = parts.iter().find_map(|(words, _)| {
        let (name, args) = command_words(words);
        (name == "gh" && args.first().is_some_and(|arg| arg == "pr") && args.get(1).is_some_and(|arg| arg == "create")).then(|| {
            words
                .windows(2)
                .find(|pair| pair[0] == "--title" || pair[0] == "-t")
                .map(|pair| pair[1].clone())
                .unwrap_or_else(|| "A new pull request".to_owned())
        })
    });
    let info = match (git_push, cwd) {
        (Some((words, _)), Some(cwd)) => Some(git_push_info(words, cwd)),
        _ => None,
    };
    if git_push.is_none() && pull_request.is_none() {
        facts[0] = fact(FactMark::Outside, "Publishes changes off your computer");
    }
    let push = match (info, pull_request) {
        (None, None) => None,
        (info, pull_request) => {
            let mut info = info.unwrap_or_default();
            info.pull_request = pull_request;
            Some(info)
        }
    };
    PermissionRequest { kind: RequestKind::Push, subject: line.trim().to_owned(), facts, push, ..Default::default() }
}

/// Git's empty tree: what a branch's first commit is diffed from.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `feat/x → origin` and `3 commits · 4 files · +38 −11` for a `git push`.
fn git_push_info(words: &[String], cwd: &Path) -> PushInfo {
    let git =
        |args: &[&str]| crate::subagent::isolation::git(cwd, args).ok().map(|out| out.trim().to_owned()).filter(|out| !out.is_empty());
    let after: Vec<&String> =
        words.iter().skip_while(|word| word.as_str() != "push").skip(1).filter(|word| !word.starts_with('-')).collect();
    let branch = after
        .get(1)
        .map(|refspec| refspec.split(':').next().unwrap_or(refspec).to_owned())
        .or_else(|| git(&["rev-parse", "--abbrev-ref", "HEAD"]))
        .unwrap_or_else(|| "HEAD".to_owned());
    let remote = after.first().map(|remote| (*remote).clone()).unwrap_or_else(|| "origin".to_owned());
    let base = format!("{remote}/{branch}");
    let range = if git(&["rev-parse", "--verify", "--quiet", &base]).is_some() { format!("{base}..{branch}") } else { String::new() };
    let commits =
        if range.is_empty() { git(&["rev-list", "--count", &branch, "--not", "--remotes"]) } else { git(&["rev-list", "--count", &range]) };
    // Nothing of the branch on the remote: what it sends is its commits
    // no remote has, from the parent of the oldest (or from nothing, when
    // the branch's first commit is among them).
    let diff_base = if range.is_empty() {
        git(&["merge-base", &branch, &format!("{remote}/HEAD")])
            .or_else(|| {
                let oldest = git(&["rev-list", "--reverse", &branch, "--not", "--remotes"])?.lines().next()?.to_owned();
                Some(git(&["rev-parse", "--verify", "--quiet", &format!("{oldest}^")]).unwrap_or_else(|| EMPTY_TREE.to_owned()))
            })
            .map(|base| format!("{base}..{branch}"))
    } else {
        Some(range.clone())
    };
    let shortstat = diff_base.and_then(|range| git(&["diff", "--shortstat", &range]));
    let stats = commits.and_then(|count| count.parse::<usize>().ok()).map(|count| {
        let mut text = format!("{count} {}", if count == 1 { "commit" } else { "commits" });
        if let Some((files, added, removed)) = shortstat.as_deref().map(parse_shortstat) {
            text.push_str(&format!(" · {files} {} · +{added} −{removed}", if files == 1 { "file" } else { "files" }));
        }
        text
    });
    PushInfo { target: format!("{branch} → {remote}"), stats, pull_request: None }
}

/// Files, lines added and removed from `git diff --shortstat`.
fn parse_shortstat(text: &str) -> (usize, usize, usize) {
    let mut out = (0, 0, 0);
    for part in text.split(',') {
        let mut words = part.split_whitespace();
        let Some(n) = words.next().and_then(|n| n.parse().ok()) else { continue };
        match words.next() {
            Some(word) if word.starts_with("file") => out.0 = n,
            Some(word) if word.starts_with("insertion") => out.1 = n,
            Some(word) if word.starts_with("deletion") => out.2 = n,
            _ => {}
        }
    }
    out
}

fn edit(tool: &str, args: &Value, cwd: Option<&Path>, project: Option<&str>) -> PermissionRequest {
    let mut entries: Vec<&Value> = Vec::new();
    if args.get("path").and_then(Value::as_str).is_some_and(|p| !p.trim().is_empty())
        || args.get("diff").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty())
    {
        entries.push(args);
    }
    if let Some(files) = args.get("files").and_then(Value::as_array) {
        entries.extend(files.iter());
    }
    if entries.is_empty() {
        entries.push(args);
    }
    let paths: Vec<String> = paths(args);
    if deletes_a_file(args) {
        let files: Vec<String> = entries
            .iter()
            .filter(|entry| deletes_a_file(entry))
            .flat_map(|entry| paths_of_entry(entry))
            .map(|path| shown_path(&path, cwd))
            .take(FILES)
            .collect();
        return PermissionRequest {
            kind: RequestKind::Delete,
            subject: files.first().cloned().unwrap_or_default(),
            facts: vec![fact(FactMark::Undo, format!("Go to {}. Undo works from the task.", dove_os::trash::NAME))],
            files,
            ..Default::default()
        };
    }
    let diff = entries.iter().flat_map(|entry| diff_lines(tool, entry)).take(DIFF_LINES).collect();
    let outside = cwd.and_then(|cwd| paths.iter().find(|path| is_outside(path, cwd)).cloned());
    match outside {
        Some(path) => {
            let full = cwd.map_or_else(|| path.clone(), |cwd| crate::tools::util::resolve_path(cwd, &path).display().to_string());
            PermissionRequest {
                kind: RequestKind::EditOutside,
                facts: vec![fact(FactMark::Warn, reach(&full, project))],
                subject: full,
                diff,
                ..Default::default()
            }
        }
        None => {
            let mut subject = paths.first().map(|path| shown_path(path, cwd)).unwrap_or_default();
            if paths.len() > 1 {
                subject.push_str(&format!(" and {} more", paths.len() - 1));
            }
            PermissionRequest {
                kind: RequestKind::Edit,
                subject,
                facts: vec![fact(FactMark::Check, "Changes still wait for you to Keep them")],
                diff,
                ..Default::default()
            }
        }
    }
}

/// Paths touched by a single edit/write object: `path`, `to`, and any
/// `---`/`+++` file headers inside a unified `diff`.
fn paths_of_entry(entry: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["path", "to"] {
        if let Some(path) = entry.get(key).and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()) {
            out.push(path.to_owned());
        }
    }
    if let Some(diff) = entry.get("diff").and_then(Value::as_str) {
        let fallback = entry.get("path").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty());
        if let Ok(files) = crate::tools::edit::udiff::parse(diff, fallback) {
            for file in files {
                if let Some(old) = file.old_path.filter(|p| !p.trim().is_empty()) {
                    out.push(old);
                }
                if let Some(new) = file.new_path.filter(|p| !p.trim().is_empty()) {
                    out.push(new);
                }
            }
        } else {
            // Even if a hunk fails strict parsing, still inspect any `---`/`+++`
            // headers so malformed diffs cannot smuggle paths past checks.
            for line in diff.lines() {
                for (prefix, side) in [("--- ", "a/"), ("+++ ", "b/")] {
                    if let Some(rest) = line.strip_prefix(prefix) {
                        let raw = rest.split('\t').next().unwrap_or(rest).trim();
                        let raw = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(raw);
                        if !raw.is_empty() && raw != "/dev/null" {
                            out.push(raw.strip_prefix(side).unwrap_or(raw).to_owned());
                        }
                    }
                }
            }
        }
    }
    out
}

/// Every file an `edit` or `write` call names (including top-level `path`
/// alongside `files`, move destinations `to`, and unified-diff headers).
pub fn paths(args: &Value) -> Vec<String> {
    let mut out = paths_of_entry(args);
    if let Some(files) = args.get("files").and_then(Value::as_array) {
        for entry in files {
            out.extend(paths_of_entry(entry));
        }
    }
    out
}

/// Whether an `edit` or `write` call changes a file outside `cwd`.
pub fn reaches_outside(tool: &str, args: &Value, cwd: &Path) -> bool {
    matches!(tool, "edit" | "write") && paths(args).into_iter().any(|path| is_outside(&path, cwd))
}

/// Whether an `edit` or `write` call changes what agents may do: permission
/// rules, project/agent settings, MCP configs, trust files, project flows,
/// git hooks, or credential stores (following symlinks as well as lexical paths).
pub fn changes_rules(tool: &str, args: &Value, cwd: &Path, agent_dir: Option<&Path>) -> bool {
    if !matches!(tool, "edit" | "write") {
        return false;
    }
    let norm = |path: &Path| crate::tools::util::lexical_normalize(path).to_string_lossy().replace('\\', "/").to_lowercase();
    let canon = |path: &Path| crate::tools::util::canonical_key(path).to_string_lossy().replace('\\', "/").to_lowercase();
    let guarded_files: Vec<PathBuf> = [
        Some(rules::project_file(cwd)),
        Some(cwd.join(".dove").join("settings.json")),
        Some(cwd.join(".dove").join("settings.jsonc")),
        Some(cwd.join(".mcp.json")),
        Some(cwd.join("mcp.json")),
        agent_dir.map(rules::user_file),
        agent_dir.map(|dir| dir.join("config.json")),
        agent_dir.and_then(Path::parent).map(|dir| dir.join("settings.json")),
        agent_dir.and_then(Path::parent).map(|dir| dir.join("settings.jsonc")),
        agent_dir.map(super::trust::file),
        agent_dir.map(|dir| dir.join("mcp-trust.json")),
        agent_dir.map(|dir| dir.join("mcp.json")),
        agent_dir.map(|dir| dir.join(".mcp.json")),
        agent_dir.map(|dir| dir.join("auth.db")),
        agent_dir.map(|dir| dir.join("auth.key")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let guarded_dirs: Vec<PathBuf> = vec![cwd.join(".dove").join("flows"), cwd.join(".git").join("hooks")];

    let matches_file = |target: &Path| {
        let tn = norm(target);
        let tc = canon(target);
        guarded_files.iter().any(|g| {
            let gn = norm(g);
            let gc = canon(g);
            tn == gn || tc == gc || tc == gn || tn == gc
        })
    };
    let matches_dir = |target: &Path| {
        let tn = crate::tools::util::lexical_normalize(target);
        let tc = crate::tools::util::canonical_key(target);
        guarded_dirs.iter().any(|dir| {
            let dn = crate::tools::util::lexical_normalize(dir);
            let dc = crate::tools::util::canonical_key(dir);
            dove_os::paths::within(&dn, &tn) || dove_os::paths::within(&dc, &tc)
        })
    };

    paths(args).into_iter().any(|path| {
        let resolved = crate::tools::util::resolve_path(cwd, &path);
        matches_file(&resolved) || matches_dir(&resolved)
    })
}

/// Whether `path` (as the call names it) is outside `cwd`, compared the
/// way the file system tells names apart: as spelled, or where the links
/// on its way lead.
pub fn is_outside(path: &str, cwd: &Path) -> bool {
    use crate::tools::util::{canonical_key, lexical_normalize, resolve_path};
    let full = lexical_normalize(&resolve_path(cwd, path));
    let root = lexical_normalize(cwd);
    !dove_os::paths::within(&root, &full) || !dove_os::paths::within(&canonical_key(&root), &canonical_key(&full))
}

/// What an edit outside the project reaches.
fn reach(path: &str, project: Option<&str>) -> String {
    let lower = path.replace('\\', "/").to_lowercase();
    if lower.contains("/.cargo/") {
        "Affects every Rust project on this computer".to_owned()
    } else if lower.ends_with("/.gitconfig") || lower.contains("/.config/git/") {
        "Affects every git repository on this computer".to_owned()
    } else if lower.ends_with("/.npmrc") {
        "Affects every npm project on this computer".to_owned()
    } else if lower.contains("/.ssh/") {
        "Changes how this computer signs in to servers".to_owned()
    } else {
        format!("Outside {}", project.unwrap_or("the project"))
    }
}

/// `path` as the project names it (relative inside it), with `/`.
fn shown_path(path: &str, cwd: Option<&Path>) -> String {
    match cwd {
        Some(cwd) => crate::tools::util::display_path(cwd, &crate::tools::util::resolve_path(cwd, path)),
        None => path.replace('\\', "/"),
    }
}

/// The lines an edit or a write adds and removes.
fn diff_lines(tool: &str, entry: &Value) -> Vec<String> {
    let lines = |prefix: &str, text: &str| text.lines().map(|line| format!("{prefix} {line}")).collect::<Vec<_>>();
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    if tool == "write" {
        return text("content").map(|content| lines("+", content)).unwrap_or_default();
    }
    if let Some(diff) = text("diff") {
        return diff
            .lines()
            .filter(|line| (line.starts_with('+') || line.starts_with('-')) && !line.starts_with("+++") && !line.starts_with("---"))
            .map(|line| format!("{} {}", &line[..1], &line[1..]))
            .collect();
    }
    let mut out = Vec::new();
    for edit in entry.get("edits").and_then(Value::as_array).into_iter().flatten() {
        out.extend(edit.get("old").and_then(Value::as_str).map(|old| lines("-", old)).unwrap_or_default());
        out.extend(edit.get("new").and_then(Value::as_str).map(|new| lines("+", new)).unwrap_or_default());
    }
    for change in entry.get("changes").and_then(Value::as_array).into_iter().flatten() {
        out.extend(change.get("text").and_then(Value::as_str).map(|text| lines("+", text)).unwrap_or_default());
    }
    if let Some(new) = text("text") {
        out.extend(lines("+", new));
    }
    out
}

fn web(args: &Value) -> PermissionRequest {
    let url = args.get("url").and_then(Value::as_str).or_else(|| args.get("query").and_then(Value::as_str)).unwrap_or_default();
    let searches = args.get("url").is_none() && args.get("query").is_some();
    PermissionRequest {
        kind: RequestKind::Internet,
        subject: if searches { format!("Search: {url}") } else { format!("GET {url}") },
        facts: vec![
            fact(FactMark::Check, if searches { "Only reads the results" } else { "Only reads the page" }),
            fact(
                FactMark::Lock,
                if searches { "Sends the search, nothing from your code" } else { "Sends the address, nothing from your code" },
            ),
        ],
        ..Default::default()
    }
}

fn browser(args: &Value) -> PermissionRequest {
    let urls = super::browser_urls(args);
    let url = urls.iter().copied().find(|url| !is_local_url(url)).or_else(|| urls.first().copied()).unwrap_or_default();
    let mut facts = vec![fact(FactMark::Eye, "Opens the page in a browser it drives")];
    if !is_local_url(url) {
        facts.push(fact(FactMark::Warn, "Can click and fill in forms on the site"));
    }
    PermissionRequest { kind: RequestKind::Internet, subject: format!("Open {url}"), facts, ..Default::default() }
}

fn computer(args: &Value) -> PermissionRequest {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("use");
    PermissionRequest {
        kind: RequestKind::Computer,
        subject: action.replace('_', " "),
        facts: vec![
            fact(FactMark::Warn, "Moves the mouse and types in your other apps"),
            fact(FactMark::Eye, "Sees what's on your screen"),
        ],
        ..Default::default()
    }
}

fn mcp(tool: &str, args: &Value, tier: Tier) -> PermissionRequest {
    let name = tool.trim_start_matches("mcp__");
    let detail = match args {
        Value::Object(object) if !object.is_empty() => {
            let shown: Vec<String> = object
                .iter()
                .take(3)
                .map(|(key, value)| match value {
                    Value::String(text) => format!("{key}: {}", text.chars().take(60).collect::<String>()),
                    other => format!("{key}: {}", other.to_string().chars().take(60).collect::<String>()),
                })
                .collect();
            format!("{name}  {}", shown.join(", "))
        }
        _ => name.to_owned(),
    };
    let facts = vec![if tier == Tier::Read {
        fact(FactMark::Check, "Only reads")
    } else {
        fact(FactMark::Warn, "Can change things through this tool")
    }];
    PermissionRequest { kind: RequestKind::Mcp, subject: detail, facts, ..Default::default() }
}

/// Arguments that say where an MCP tool acts ("create issue in
/// doveide/dove").
const MCP_PLACES: &[&str] = &["repo", "repository", "project", "channel", "team", "workspace", "space", "board", "database"];
/// The longest argument a request's subject quotes.
const MCP_QUOTE: usize = 48;

/// A request for a call of an MCP server's tool, as the call's card names
/// them: "Wants to use GitHub", "create issue in doveide/dove", whether it
/// only reads or acts there, and the login it uses. A tool that names local
/// files (`args`, as sent; relative paths are under `cwd`) shows them: "edit
/// file notes.py", the lines a file tool's edit or write adds and removes,
/// and whether Undo can put them back: the files it changes in the project
/// are the call's edits, outside it they aren't.
pub fn of_mcp_server(request: &mut PermissionRequest, card: &McpCard, args: &Value, cwd: Option<&Path>) {
    let McpCard::Call { server, mcp_name, arguments, signed_in } = card else { return };
    let title = server_title(server);
    if server == super::binary::SERVER {
        of_binary(request, mcp_name, args);
        request.kind = RequestKind::Mcp;
        // The engine stays unnamed in what people read ("Wants to use binary
        // analysis"): it is Dove's own.
        request.server = Some(BINARY_SERVER_TITLE.to_owned());
        return;
    }
    let words = tool_words(mcp_name);
    let place = arguments.iter().find(|argument| MCP_PLACES.contains(&argument.name.as_str()));
    let quote = arguments
        .iter()
        .find(|argument| !argument.value.is_empty() && argument.value.chars().count() <= MCP_QUOTE && !argument.value.contains('\n'));
    // A tool that acts in a place (a repository) names its files there.
    let paths = match args.as_object() {
        Some(args) if place.is_none() => mcp_paths(args),
        _ => Vec::new(),
    };
    let shown: Vec<String> = paths.iter().map(|path| shown_path(path, cwd)).collect();
    let moved = [args.get("source"), args.get("destination")].map(|path| path.and_then(Value::as_str).map(|path| shown_path(path, cwd)));
    request.subject = match (moved, shown.first(), place, quote) {
        ([Some(from), Some(to)], ..) => format!("{words} {from} → {to}"),
        (_, Some(path), ..) => format!("{words} {path}"),
        (_, None, Some(place), _) => format!("{words} in {}", place.value),
        (_, None, None, Some(quote)) => format!("{words} \"{}\"", quote.value),
        (_, None, None, None) => words,
    };
    request.diff = mcp_diff(mcp_name, args);
    // More files than the subject names are listed under it.
    request.files = if shown.len() > 1 && request.subject.ends_with(&shown[0]) { shown } else { Vec::new() };
    let reads = request.facts.iter().any(|fact| fact.mark == FactMark::Check);
    request.facts = vec![if reads {
        fact(FactMark::Check, format!("Only reads from {title}"))
    } else {
        fact(FactMark::Outside, format!("Can change things in {title}"))
    }];
    if !reads && let Some(cwd) = cwd {
        let project = request.project.as_deref().unwrap_or("the project");
        // Where it leads, as the call's edits are found (`/private/tmp` is `/tmp`).
        let root = crate::tools::util::canonical_key(cwd);
        let leads_out = |path: &str| {
            let key = crate::tools::util::canonical_key(&crate::tools::util::resolve_path(cwd, path));
            !dove_os::paths::within(&root, &key)
        };
        match paths.iter().find(|path| leads_out(path)) {
            Some(outside) => {
                let full = crate::tools::util::resolve_path(cwd, outside);
                request.facts.push(fact(FactMark::Warn, format!("Can't be undone: {} is outside {project}", full.display())));
            }
            None if !paths.is_empty() => request.facts.push(fact(FactMark::Undo, "Undo works from the task")),
            None => {}
        }
    }
    if *signed_in {
        request.facts.push(fact(FactMark::Key, format!("Uses your {title} sign-in")));
    }
    // Whatever its arguments look like (a `command` reads as a shell's).
    request.kind = RequestKind::Mcp;
    request.server = Some(title);
}

/// How a request names Dove's binary analysis server.
const BINARY_SERVER_TITLE: &str = "binary analysis";

/// A call of a Zword tool, named by what it does to which function of
/// which binary ("emulate function adjust_sample in switch-O0.dll"); a
/// gateway call (`invoke_tool`) as the tool it runs.
fn of_binary(request: &mut PermissionRequest, mcp_name: &str, args: &Value) {
    let (tool, args) = super::binary::target(mcp_name, args);
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty());
    let function = ["name", "function", "symbol"].iter().find_map(|key| text(key)).map(str::to_owned).or_else(|| {
        args.get("address").and_then(|address| match address {
            Value::Number(number) => number.as_u64().map(|address| format!("{address:#x}")),
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
            _ => None,
        })
    });
    let binary = text("path")
        .map(|path| Path::new(path).file_name().map_or_else(|| path.to_owned(), |name| name.to_string_lossy().into_owned()))
        .or_else(|| text("binary_id").map(|id| id.chars().take(12).collect()));
    let words = tool_words(&tool);
    let target = text("profile").or_else(|| text("socket"));
    request.subject = match (function, binary) {
        (Some(function), Some(binary)) => format!("{words} {function} in {binary}"),
        (Some(one), None) | (None, Some(one)) => format!("{words} {one}"),
        (None, None) => words,
    };
    if let Some(target) = target {
        request.subject.push_str(&format!(" ({target})"));
    }
    request.facts = vec![match super::binary::of(&tool) {
        Category::McpRead => fact(FactMark::Check, "Only reads the binary"),
        Category::BinaryChange => fact(FactMark::Outside, "Saves names, types or comments in Dove's analysis, not in the file"),
        Category::BinaryEmulate => fact(FactMark::Lock, "Runs the code in Dove's emulator, not on this computer"),
        Category::BinaryDebug => fact(FactMark::Warn, "Starts or controls a program on this computer under the debugger"),
        Category::BinaryLibraries => fact(FactMark::Eye, "Reads the static libraries installed on this computer"),
        Category::BinaryWrite => fact(FactMark::Warn, "Writes a file from the binary"),
        _ => fact(FactMark::Warn, "Can change things through this tool"),
    }];
}

/// The arguments of an MCP tool call that name local files, as sent: the
/// strings (or lists of them) under a name like `path`, `paths`,
/// `file_path`, `source`, `destination` or `directory`.
pub(crate) fn mcp_paths(args: &Map<String, Value>) -> Vec<&str> {
    const WORDS: &[&str] = &["path", "paths", "file", "files", "filename", "filepath", "dir", "directory", "folder"];
    let names_a_file = |key: &str| {
        let words = tool_words(key).to_ascii_lowercase();
        words.split(' ').any(|word| WORDS.contains(&word)) || matches!(key, "source" | "destination" | "src" | "dest")
    };
    let mut paths: Vec<&str> = args
        .iter()
        .filter(|(key, _)| names_a_file(key))
        .flat_map(|(_, value)| match value {
            Value::String(text) => vec![text.as_str()],
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        })
        .map(str::trim)
        .filter(|path| !path.is_empty() && !path.contains('\n') && !path.contains("://"))
        .collect();
    // A move's source first, whatever order the arguments came in.
    if let Some(source) = args.get("source").and_then(Value::as_str).map(str::trim)
        && let Some(at) = paths.iter().position(|path| *path == source)
    {
        let source = paths.remove(at);
        paths.insert(0, source);
    }
    paths.truncate(FILES);
    paths
}

/// The lines a file tool of an MCP server (`edit_file`, `write_file`,
/// `create_file`) removes and adds.
fn mcp_diff(mcp_name: &str, args: &Value) -> Vec<String> {
    let lines = |prefix: &str, text: &str| text.lines().map(|line| format!("{prefix} {line}")).collect::<Vec<_>>();
    let text = |value: &Value, keys: &[&str]| keys.iter().find_map(|key| value.get(*key).and_then(Value::as_str)).map(str::to_owned);
    let diff: Vec<String> = match mcp_name {
        "edit_file" => args
            .get("edits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|edit| {
                let old = text(edit, &["oldText", "old_text", "old_string", "old"]).unwrap_or_default();
                let new = text(edit, &["newText", "new_text", "new_string", "new"]).unwrap_or_default();
                lines("-", &old).into_iter().chain(lines("+", &new))
            })
            .collect(),
        "write_file" | "create_file" => text(args, &["content", "text"]).map(|content| lines("+", &content)).unwrap_or_default(),
        _ => Vec::new(),
    };
    diff.into_iter().take(DIFF_LINES).collect()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn run(line: &str) -> PermissionRequest {
        describe("bash", &json!({ "command": line }), Tier::Exec, None, None)
    }

    fn marks(request: &PermissionRequest) -> Vec<(FactMark, &str)> {
        request.facts.iter().map(|fact| (fact.mark, fact.text.as_str())).collect()
    }

    #[test]
    fn a_bench_only_reads_builds_in_release_and_stays_offline() {
        let request = run("cargo bench -p dove-git gutter");
        assert_eq!(request.kind, RequestKind::Run);
        assert_eq!(
            marks(&request),
            [
                (FactMark::Check, "Only reads your files"),
                (FactMark::Clock, "Builds in release mode"),
                (FactMark::Offline, "Doesn't use the internet")
            ]
        );
        assert_eq!(marks(&run("python make_report.py")), [(FactMark::Offline, "Doesn't use the internet")], "nothing claimed for a script");
    }

    #[test]
    fn an_install_warns_and_offers_no_scripts() {
        let request = run("npm install csv-writer-pro");
        assert_eq!(request.kind, RequestKind::Install);
        assert_eq!(request.facts[0].text, "Runs code from the internet when it installs");
        assert_eq!(request.facts[1].text, "Downloads csv-writer-pro and what it needs");
        assert_eq!(request.safer.as_deref(), Some("npm install csv-writer-pro --ignore-scripts"));
        assert_eq!(run("cd web && npm i csv --ignore-scripts").safer, None, "already without scripts");
        assert_eq!(run("cd web && npm i csv").safer.as_deref(), Some("cd web && npm i csv --ignore-scripts"));
        assert_eq!(run("pip install requests").safer, None, "pip has no such switch");
    }

    #[test]
    fn a_download_reads_and_an_upload_sends() {
        let get = run("curl -sL https://docs.rs/notify/7.0/notify/struct.Debouncer.html");
        assert_eq!(get.subject, "GET https://docs.rs/notify/7.0/notify/struct.Debouncer.html");
        assert_eq!(get.facts[0].text, "Only reads the page");
        let post = run("curl -d @notes.txt https://paste.example.com");
        assert_eq!(post.facts[0], fact(FactMark::Warn, "Sends data to paste.example.com"));
        let web = describe("web", &json!({ "url": "https://docs.rs/x" }), Tier::Exec, None, None);
        assert_eq!(web.subject, "GET https://docs.rs/x");
    }

    #[test]
    fn a_push_describes_what_it_sends_and_names_the_pull_request() {
        let request = run("git push origin feat/x && gh pr create --title \"Make the gutter debounce configurable\"");
        assert_eq!(request.kind, RequestKind::Push);
        assert_eq!(request.facts[0], fact(FactMark::Outside, "Sends changes off your computer"));
        assert_eq!(request.push.and_then(|push| push.pull_request).as_deref(), Some("Make the gutter debounce configurable"));
        assert_eq!(run("npm publish").facts[0], fact(FactMark::Outside, "Publishes changes off your computer"));
        assert_eq!(parse_shortstat(" 4 files changed, 38 insertions(+), 11 deletions(-)"), (4, 38, 11));
        assert_eq!(parse_shortstat(" 1 file changed, 2 deletions(-)"), (1, 0, 2));
    }

    #[test]
    fn a_push_of_a_branch_no_remote_has_counts_all_it_sends() {
        let dir = std::env::temp_dir().join(format!("dove-push-info-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q", "-b", "feat/x"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "a"]);
        std::fs::write(dir.join("b.txt"), "three\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "b"]);
        let words: Vec<String> = ["git", "push", "-u", "origin", "feat/x"].map(String::from).to_vec();
        let info = git_push_info(&words, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(info.target, "feat/x → origin");
        assert_eq!(info.stats.as_deref(), Some("2 commits · 2 files · +3 −0"));
    }

    #[test]
    fn deletes_list_their_files() {
        let cwd = Path::new("C:/code/dove");
        let args = json!({ "files": [
            { "path": "crates/dove/src/settings_v1/mod.rs", "kind": "file", "op": "delete" },
            { "path": "crates/dove/src/settings_v1/load.rs", "kind": "file", "op": "delete" }
        ]});
        let request = describe("edit", &args, Tier::Write, Some(cwd), None);
        assert_eq!(request.kind, RequestKind::Delete);
        assert_eq!(request.files, ["crates/dove/src/settings_v1/mod.rs", "crates/dove/src/settings_v1/load.rs"]);
        assert_eq!(request.facts[0].mark, FactMark::Undo);
        let rm = run("rm -rf target/ old.txt");
        assert_eq!(rm.files, ["target/", "old.txt"]);
        assert_eq!(rm.facts[0].mark, FactMark::Warn, "a command deletes for good");
    }

    #[test]
    fn an_edit_outside_the_project_shows_its_lines_and_reach() {
        // Absolute paths of this OS: `C:/…` is a relative path on Unix.
        let (cwd, config) = if cfg!(windows) {
            (Path::new("C:/code/dove"), "C:/Users/you/.cargo/config.toml")
        } else {
            (Path::new("/code/dove"), "/Users/you/.cargo/config.toml")
        };
        let args = json!({ "path": config, "content": "[target.x86_64-pc-windows-msvc]\nlinker = \"rust-lld\"" });
        let request = describe("write", &args, Tier::Write, Some(cwd), Some("Use the mold linker.".into()));
        assert_eq!(request.kind, RequestKind::EditOutside);
        assert_eq!(request.facts[0].text, "Affects every Rust project on this computer");
        assert_eq!(request.diff, ["+ [target.x86_64-pc-windows-msvc]", "+ linker = \"rust-lld\""]);
        assert_eq!(request.project.as_deref(), Some("dove"));
        assert!(!is_outside("src/../src/a.rs", cwd));
        assert!(is_outside("../other/a.rs", cwd));
        let inside = describe("edit", &json!({ "path": "src/a.rs", "edits": [{ "old": "a", "new": "b" }] }), Tier::Write, Some(cwd), None);
        assert_eq!((inside.kind, inside.diff), (RequestKind::Edit, vec!["- a".to_owned(), "+ b".to_owned()]));
    }

    #[test]
    fn the_why_is_the_last_paragraph_at_most_two_sentences() {
        assert_eq!(why_from("Looked around.\n\nTo check the wait. It matters. More."), Some("To check the wait. It matters.".into()));
        assert_eq!(why_from("   "), None);
    }

    #[test]
    fn an_mcp_request_names_its_server_what_it_does_and_where() {
        use dove_agent_model::McpArgument;
        let argument = |name: &str, value: &str| McpArgument { name: name.into(), value: value.into() };
        let card = |arguments: Vec<McpArgument>, signed_in: bool| McpCard::Call {
            server: "github".into(),
            mcp_name: "create_issue".into(),
            arguments,
            signed_in,
        };
        let asked = |card: &McpCard, tier: Tier| {
            let mut request = describe("mcp__github_create_issue", &json!({}), tier, None, None);
            of_mcp_server(&mut request, card, &json!({}), None);
            request
        };
        let request = asked(&card(vec![argument("title", "Gutter flickers"), argument("repo", "doveide/dove")], true), Tier::Write);
        assert_eq!((request.server.as_deref(), request.subject.as_str()), (Some("GitHub"), "create issue in doveide/dove"));
        assert_eq!(marks(&request), [(FactMark::Outside, "Can change things in GitHub"), (FactMark::Key, "Uses your GitHub sign-in")]);
        let request = asked(&card(vec![argument("body", &"long ".repeat(20)), argument("title", "Gutter flickers")], false), Tier::Read);
        assert_eq!(request.subject, "create issue \"Gutter flickers\"", "the first short argument, quoted");
        assert_eq!(marks(&request), [(FactMark::Check, "Only reads from GitHub")]);
        assert_eq!(asked(&card(Vec::new(), false), Tier::Write).subject, "create issue");
    }

    #[test]
    fn a_zword_request_names_the_function_and_the_binary_it_acts_on() {
        let asked = |mcp_name: &str, args: Value| {
            let card = McpCard::Call { server: "zword".into(), mcp_name: mcp_name.into(), arguments: Vec::new(), signed_in: false };
            let mut request = describe(&format!("mcp__zword_{mcp_name}"), &args, Tier::Write, None, None);
            of_mcp_server(&mut request, &card, &args, None);
            request
        };
        let emulate = asked("emulate_function", json!({ "path": "bin/switch-O0.dll", "name": "adjust_sample", "args": [1] }));
        assert_eq!(
            (emulate.server.as_deref(), emulate.subject.as_str()),
            (Some("binary analysis"), "emulate function adjust_sample in switch-O0.dll")
        );
        assert_eq!(marks(&emulate), [(FactMark::Lock, "Runs the code in Dove's emulator, not on this computer")]);
        let gateway = asked(
            "invoke_tool",
            json!({ "name": "patch_write", "arguments": "{\"binary_id\":\"867816f8a714a87f5f573e\",\"address\":6442455040}" }),
        );
        assert_eq!(gateway.subject, "patch write 0x180001000 in 867816f8a714", "the tool the gateway runs, its JSON arguments read");
        assert_eq!(marks(&gateway), [(FactMark::Warn, "Writes a file from the binary")]);
    }

    #[test]
    fn an_mcp_file_tool_shows_its_files_its_lines_and_whether_undo_puts_them_back() {
        let cwd = if cfg!(windows) { Path::new("C:/code/notes-app") } else { Path::new("/code/notes-app") };
        let asked = |mcp_name: &str, args: Value| {
            let card = McpCard::Call { server: "fs".into(), mcp_name: mcp_name.into(), arguments: Vec::new(), signed_in: false };
            let mut request = describe(&format!("mcp__fs_{mcp_name}"), &args, Tier::Write, Some(cwd), None);
            of_mcp_server(&mut request, &card, &args, Some(cwd));
            request
        };
        let edit = asked(
            "edit_file",
            json!({ "path": cwd.join("notes.py").to_string_lossy(), "edits": [{ "oldText": "x = 1", "newText": "x = 2\ny = 3" }], "dryRun": false }),
        );
        assert_eq!((edit.server.as_deref(), edit.subject.as_str()), (Some("FS"), "edit file notes.py"));
        assert_eq!(edit.diff, ["- x = 1", "+ x = 2", "+ y = 3"]);
        assert_eq!(marks(&edit), [(FactMark::Outside, "Can change things in FS"), (FactMark::Undo, "Undo works from the task")]);
        assert!(edit.files.is_empty(), "the subject names its one file");
        let write = asked("write_file", json!({ "path": "src/new.py", "content": "print(1)" }));
        assert_eq!((write.subject.as_str(), write.diff.as_slice()), ("write file src/new.py", ["+ print(1)".to_owned()].as_slice()));
        let moved = asked("move_file", json!({ "destination": "old/notes.py", "source": "notes.py" }));
        assert_eq!(moved.subject, "move file notes.py → old/notes.py");
        let outside = if cfg!(windows) { "C:/Users/you/notes.txt" } else { "/Users/you/notes.txt" };
        let reach = asked("write_file", json!({ "path": outside, "content": "x" }));
        assert_eq!(reach.facts[1].mark, FactMark::Warn);
        assert!(reach.facts[1].text.starts_with("Can't be undone: ") && reach.facts[1].text.ends_with(" is outside notes-app"));
        let several = asked("read_multiple_files", json!({ "paths": ["a.py", "b.py"] }));
        assert_eq!(
            (several.subject.as_str(), several.files.as_slice()),
            ("read multiple files a.py", ["a.py".to_owned(), "b.py".to_owned()].as_slice())
        );
        let unrelated = asked("send_message", json!({ "profile": "work", "text": "hi" }));
        assert_eq!((unrelated.subject.as_str(), unrelated.facts.len()), ("send message", 1), "no file named");
    }

    #[test]
    fn a_request_shows_all_its_command_does() {
        let mcp = describe("mcp__ssh_exec", &json!({ "command": "ls /srv" }), Tier::Write, None, None);
        assert_eq!(mcp.kind, RequestKind::Mcp, "an MCP tool's `command` is no local command");
        assert!(mcp.facts.iter().all(|fact| fact.text != "Only reads your files" && fact.text != "Doesn't use the internet"));
        let more = run("curl -sL https://docs.rs/x; python3 build.py");
        assert_eq!(more.subject, "curl -sL https://docs.rs/x; python3 build.py");
        let service = describe("service", &json!({ "op": "start", "command": "npm install && npm run dev" }), Tier::Exec, None, None);
        assert_eq!(service.kind, RequestKind::Install);
    }

    #[test]
    fn a_folder_spelled_in_other_letters_is_outside_where_case_counts() {
        let cwd = if cfg!(windows) { Path::new("C:/code/dove") } else { Path::new("/code/dove") };
        assert_eq!(is_outside("../Dove/x.rs", cwd), !dove_os::paths::is_case_insensitive(cwd));
        assert!(!is_outside("../dove/x.rs", cwd));
        assert!(is_outside("../dove2/x.rs", cwd), "a folder whose name starts the same");
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_through_a_link_that_leads_out_of_the_project_is_outside() {
        let (project, outside) = (crate::session::testing::TempDir::new(), crate::session::testing::TempDir::new());
        std::os::unix::fs::symlink(outside.path(), project.path().join("shared")).unwrap();
        project.write("src/a.rs", "x");
        assert!(is_outside("shared/a.rs", project.path()));
        assert!(is_outside("shared/new/b.rs", project.path()), "a file not there yet");
        assert!(!is_outside("src/a.rs", project.path()));
        assert!(!is_outside("src/new.rs", project.path()));
    }
}
