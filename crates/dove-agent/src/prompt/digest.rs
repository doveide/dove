//! The project at a session's start, for its first user message: whether it
//! is a git repository, its manifests (names, scripts, test commands), the
//! toolchains those need on `PATH`, and its folders two levels down —
//! what an agent otherwise spends its first steps listing and reading. An
//! empty folder's digest lists the toolchains installed for the common
//! stacks, with their versions ([`toolchains`]).
//!
//! It goes in the first user message, never the system prompt: the system
//! block is the same bytes for every session and project, and is cached as
//! such. The digest fits a token budget: candidates are taken greedily by
//! value per token (git, the root manifests and the toolchains first, then
//! the top-level entries, then what they hold), and shown in a fixed order.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::tools::read::summarised;

mod toolchains;

/// The digest's first characters: how the user's own text is told from it.
pub const OPEN: &str = "<project-digest>";
const CLOSE: &str = "</project-digest>";
/// Tokens the digest may take: under a step's worth of uncached input,
/// against the steps of listing and reading it saves.
pub const BUDGET_TOKENS: usize = 1500;
/// Bytes of a manifest read.
const MANIFEST_BYTES: u64 = 64 * 1024;
/// Scripts, targets or binaries named per manifest.
const MAX_NAMED: usize = 12;
/// Entries walked two levels down before the rest are only counted.
const MAX_WALKED: usize = 4000;

/// Whether a user message's text block is a digest.
pub fn is_digest(text: &str) -> bool {
    text.starts_with(OPEN)
}

/// The digest of `cwd` within [`BUDGET_TOKENS`], toolchains looked up on
/// `PATH` (for an empty folder, the installed ones with their versions,
/// waiting at most [`TOOLCHAINS_WAIT`] for them).
pub fn digest(cwd: &Path) -> String {
    digest_inner(cwd, BUDGET_TOKENS, &on_path, &|| toolchains::installed(TOOLCHAINS_WAIT), None)
}

/// Like [`digest`], plus optional automatic prompt-aware `<code-graph-ir>`
/// context packing when `DOVE_EXP_GRAPH=auto`.
pub fn digest_for_prompt(cwd: &Path, prompt: &str) -> String {
    digest_inner(cwd, BUDGET_TOKENS, &on_path, &|| toolchains::installed(TOOLCHAINS_WAIT), Some(prompt))
}

/// The longest a new project's first message waits for its toolchains
/// (looked up from when its session started: [`prewarm`]).
const TOOLCHAINS_WAIT: Duration = Duration::from_secs(4);

/// Starts looking up the installed toolchains when `cwd` is empty (but for
/// hidden entries): its digest lists them.
pub fn prewarm(cwd: &Path) {
    let empty =
        std::fs::read_dir(cwd).is_ok_and(|entries| entries.flatten().all(|entry| entry.file_name().to_string_lossy().starts_with('.')));
    if empty {
        toolchains::start();
    }
}

/// Rough tokens of `text`: four characters a token, a line break one.
fn tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4) + 1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Section {
    Git,
    Manifests,
    Toolchains,
    Tree,
}

struct Item {
    section: Section,
    text: String,
    value: f64,
}

/// The digest; `installed`: the toolchains line for an empty folder.
#[cfg(test)]
pub(crate) fn digest_with(cwd: &Path, budget: usize, on_path: &dyn Fn(&str) -> bool, installed: &dyn Fn() -> Option<String>) -> String {
    digest_inner(cwd, budget, on_path, installed, None)
}

fn digest_inner(
    cwd: &Path,
    budget: usize,
    on_path: &dyn Fn(&str) -> bool,
    installed: &dyn Fn() -> Option<String>,
    prompt: Option<&str>,
) -> String {
    let tree = walk(cwd);
    let git = git_line(cwd);
    let manifests = manifests(cwd, &tree);
    if tree.top.is_empty() && tree.left_out.is_empty() {
        let git = if git.is_some() { " (a git repository)" } else { "" };
        let toolchains = installed().map_or_else(String::new, |line| format!("\n{line}"));
        return format!("{OPEN}The project folder is empty{git}: a new project.{toolchains}{CLOSE}");
    }

    let mut items = Vec::new();
    let must = 1000.0;
    if let Some(git) = git {
        items.push(Item { section: Section::Git, text: git, value: must });
    }
    for manifest in &manifests {
        let value = if manifest.nested { 6.0 } else { must };
        items.push(Item { section: Section::Manifests, text: format!("- {}", manifest.summary), value });
    }
    let wanted = toolchains(&manifests, cwd);
    if !wanted.is_empty() {
        let (found, missing): (Vec<&str>, Vec<&str>) = wanted.iter().partition(|tool| on_path(tool));
        let mut line = String::from("Toolchains on PATH: ");
        line.push_str(if found.is_empty() { "none of them" } else { "" });
        line.push_str(&found.join(", "));
        if !missing.is_empty() {
            let _ = write!(line, "; not found: {}", missing.join(", "));
        }
        items.push(Item { section: Section::Toolchains, text: line, value: must });
    }
    for (rank, entry) in tree.top.iter().enumerate() {
        items.push(Item { section: Section::Tree, text: entry.line(), value: 30.0 / (1.0 + rank as f64 / 20.0) });
        for (rank, child) in entry.children.iter().enumerate() {
            let text = format!("  {}", child.line());
            items.push(Item { section: Section::Tree, text, value: 3.0 / (1.0 + rank as f64 / 8.0) });
        }
    }

    // The frame and each section's heading, paid first.
    let head = "The project folder when this session started (it doesn't follow later changes); explore only what it leaves out.";
    let tree_heading = tree_heading(&tree);
    let mut used = tokens(OPEN) + tokens(head) + tokens(CLOSE) + tokens("Manifests:") + tokens(&tree_heading);
    let mut order: Vec<usize> = (0..items.len()).collect();
    let density = |item: &Item| item.value / tokens(&item.text) as f64;
    order.sort_by(|&a, &b| density(&items[b]).total_cmp(&density(&items[a])).then(a.cmp(&b)));
    let mut chosen = vec![false; items.len()];
    for index in order {
        let cost = tokens(&items[index].text);
        if used + cost <= budget {
            used += cost;
            chosen[index] = true;
        }
    }

    let mut out = format!("{OPEN}\n{head}\n");
    let mut section = None;
    let mut sorted: Vec<(usize, &Item)> = items.iter().enumerate().filter(|(index, _)| chosen[*index]).collect();
    sorted.sort_by_key(|(index, item)| (item.section, *index));
    for (_, item) in sorted {
        if section != Some(item.section) {
            section = Some(item.section);
            match item.section {
                Section::Manifests => out.push_str("Manifests:\n"),
                Section::Tree => {
                    out.push_str(&tree_heading);
                    out.push('\n');
                }
                Section::Git | Section::Toolchains => {}
            }
        }
        out.push_str(&item.text);
        out.push('\n');
    }
    if let Some(repo_map) = crate::tools::graph::digest_repo_map(cwd) {
        out.push_str(&repo_map);
        out.push('\n');
    }
    if let Some(prompt_text) = prompt
        && let Some(packed) = crate::tools::graph::pack::pack_prompt_context(cwd, prompt_text)
    {
        out.push_str(&packed);
        out.push('\n');
    }
    out.push_str(CLOSE);
    out
}

// ===== the tree =====

struct Entry {
    name: String,
    dir: bool,
    /// A folder's entries, and how many there are in all (unknown two
    /// levels down).
    children: Vec<Entry>,
    count: Option<usize>,
}

impl Entry {
    fn line(&self) -> String {
        match (self.dir, self.count) {
            (false, _) => self.name.clone(),
            (true, None) => format!("{}/", self.name),
            (true, Some(0)) => format!("{}/ (empty)", self.name),
            (true, Some(1)) => format!("{}/ (1 entry)", self.name),
            (true, Some(count)) => format!("{}/ ({count} entries)", self.name),
        }
    }
}

struct Tree {
    top: Vec<Entry>,
    /// Build, dependency and cache folders at the top, not listed.
    left_out: Vec<String>,
}

fn tree_heading(tree: &Tree) -> String {
    let mut heading = String::from("Files, two levels (hidden and gitignored entries left out");
    if !tree.left_out.is_empty() {
        let _ = write!(heading, "; not listed: {}", tree.left_out.iter().map(|name| format!("{name}/")).collect::<Vec<_>>().join(", "));
    }
    heading.push_str("):");
    heading
}

/// The entries two levels down that are neither hidden nor ignored, folders
/// first, then by name.
fn walk(root: &Path) -> Tree {
    let mut left_out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .max_depth(Some(2))
        .hidden(true)
        .parents(true)
        .require_git(false)
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name().to_str().is_none_or(|name| summarised(name).is_none()))
        .build();
    let mut top: Vec<Entry> = Vec::new();
    let mut walked = 0usize;
    let mut children: Vec<(PathBuf, Entry)> = Vec::new();
    for entry in walker.flatten() {
        let depth = entry.depth();
        if depth == 0 {
            continue;
        }
        walked += 1;
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        let node = Entry { name, dir, children: Vec::new(), count: None };
        if depth == 1 {
            top.push(node);
        } else if let Some(parent) = entry.path().parent() {
            children.push((parent.to_path_buf(), node));
        }
        if walked >= MAX_WALKED {
            break;
        }
    }
    for (parent, child) in children {
        let name = parent.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(folder) = top.iter_mut().find(|entry| entry.dir && entry.name == name) {
            folder.children.push(child);
        }
    }
    let by_kind_and_name = |a: &Entry, b: &Entry| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    for folder in &mut top {
        folder.count = Some(if walked >= MAX_WALKED {
            std::fs::read_dir(root.join(&folder.name)).map_or(folder.children.len(), |read| read.count())
        } else {
            folder.children.len()
        });
        folder.children.sort_by(by_kind_and_name);
    }
    top.sort_by(by_kind_and_name);
    if let Ok(read) = std::fs::read_dir(root) {
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && !name.starts_with('.') && summarised(&name).is_some() {
                left_out.push(name);
            }
        }
    }
    left_out.sort();
    Tree { top, left_out }
}

// ===== git =====

/// `Git: branch main.`, from the repository holding `cwd`; `None` outside one.
fn git_line(cwd: &Path) -> Option<String> {
    let (root, dot_git) = cwd.ancestors().find_map(|dir| {
        let dot_git = dir.join(".git");
        dot_git.exists().then(|| (dir.to_path_buf(), dot_git))
    })?;
    // A worktree's `.git` is a file naming its git directory.
    let git_dir = match std::fs::read_to_string(&dot_git) {
        Ok(text) => text.trim().strip_prefix("gitdir:").map(|dir| root.join(dir.trim())).unwrap_or(dot_git),
        Err(_) => dot_git,
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).unwrap_or_default();
    let mut line = match head.trim().strip_prefix("ref: refs/heads/") {
        Some(branch) => format!("Git: a git repository, on branch {branch}"),
        None if head.trim().is_empty() => "Git: a git repository".to_owned(),
        None => "Git: a git repository, HEAD detached".to_owned(),
    };
    if root != cwd {
        let _ = write!(line, "; its root is {}", root.display().to_string().replace('\\', "/"));
    }
    line.push('.');
    Some(line)
}

// ===== manifests =====

struct Manifest {
    /// The ecosystem, for its toolchains.
    kind: Kind,
    /// Below the top folder: one short line, worth less than the root's.
    nested: bool,
    summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Cargo,
    Node,
    Python,
    CMake,
    Go,
    Make,
    Maven,
    Gradle,
    Ruby,
    Dotnet,
    Deno,
    Other,
}

/// The manifests of the top folder, then those one and two levels down.
fn manifests(root: &Path, tree: &Tree) -> Vec<Manifest> {
    let mut found = Vec::new();
    let mut files: Vec<(String, bool)> = tree.top.iter().filter(|entry| !entry.dir).map(|entry| (entry.name.clone(), false)).collect();
    for folder in tree.top.iter().filter(|entry| entry.dir) {
        for child in &folder.children {
            if !child.dir {
                files.push((format!("{}/{}", folder.name, child.name), true));
            }
        }
    }
    for (path, nested) in files {
        let name = path.rsplit('/').next().unwrap_or(&path);
        // Nested: only the manifests that name a package of their own.
        if nested && !matches!(name, "Cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "CMakeLists.txt") {
            continue;
        }
        if let Some(manifest) = manifest(root, &path, name, nested) {
            found.push(manifest);
        }
    }
    found
}

fn read(path: &Path) -> String {
    use std::io::Read as _;
    let mut text = String::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(MANIFEST_BYTES).read_to_string(&mut text);
    }
    text
}

/// `names`, at most [`MAX_NAMED`] of them and a count of the rest.
fn named(names: &[String]) -> String {
    let mut text = names.iter().take(MAX_NAMED).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > MAX_NAMED {
        let _ = write!(text, " and {} more", names.len() - MAX_NAMED);
    }
    text
}

fn manifest(root: &Path, path: &str, name: &str, nested: bool) -> Option<Manifest> {
    let file = root.join(path);
    let dir = file.parent().unwrap_or(root);
    let has = |name: &str| dir.join(name).is_file();
    let (kind, parts) = match name {
        "Cargo.toml" => (Kind::Cargo, cargo(&read(&file), nested)),
        "package.json" => (Kind::Node, node(&read(&file), dir, nested)),
        "pyproject.toml" => (Kind::Python, pyproject(&read(&file), dir, nested)),
        "setup.py" | "setup.cfg" => (Kind::Python, vec!["Python package".to_owned()]),
        "requirements.txt" => {
            let count = read(&file).lines().filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#')).count();
            (Kind::Python, vec![format!("{count} requirements")])
        }
        "CMakeLists.txt" => (Kind::CMake, cmake(&read(&file), nested)),
        "go.mod" => {
            let text = read(&file);
            let module = text.lines().find_map(|line| line.trim().strip_prefix("module ")).map(str::trim).unwrap_or("?");
            let mut parts = vec![format!("module {module}")];
            if !nested {
                parts.push("test: go test ./...".into());
            }
            (Kind::Go, parts)
        }
        "Makefile" | "makefile" | "GNUmakefile" => (Kind::Make, make(&read(&file))),
        "pom.xml" => (Kind::Maven, vec!["Maven".into(), "test: mvn test".into()]),
        "build.gradle" | "build.gradle.kts" => {
            let wrapper = if has("gradlew") { "./gradlew" } else { "gradle" };
            (Kind::Gradle, vec!["Gradle".into(), format!("test: {wrapper} test")])
        }
        "Gemfile" => (Kind::Ruby, vec!["Bundler".into()]),
        "deno.json" | "deno.jsonc" => (Kind::Deno, vec!["Deno".into(), "test: deno test".into()]),
        "meson.build" => (Kind::Other, vec!["Meson".into(), "test: meson test -C build".into()]),
        "Package.swift" => (Kind::Other, vec!["Swift package".into(), "test: swift test".into()]),
        "mix.exs" => (Kind::Other, vec!["Mix".into(), "test: mix test".into()]),
        "build.zig" => (Kind::Other, vec!["Zig".into(), "test: zig build test".into()]),
        _ if name.ends_with(".sln") || name.ends_with(".csproj") || name.ends_with(".fsproj") => {
            (Kind::Dotnet, vec![".NET".into(), "test: dotnet test".into()])
        }
        _ => return None,
    };
    let summary = if parts.is_empty() { path.to_owned() } else { format!("{path}: {}", parts.join("; ")) };
    Some(Manifest { kind, nested, summary })
}

/// The values of a TOML section's keys, by line: `[section]` headers and
/// `key = value` (arrays possibly over several lines), enough for names,
/// members and scripts.
fn toml_sections(text: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut section = String::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line.trim_matches(|c| c == '[' || c == ']').trim().to_owned();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let mut value = value.trim().to_owned();
        if value.starts_with('[') && !value.contains(']') {
            for more in lines.by_ref() {
                value.push_str(more.trim());
                if more.contains(']') {
                    break;
                }
            }
        }
        out.push((section.clone(), key.trim().trim_matches('"').to_owned(), value));
    }
    out
}

/// The quoted strings of a TOML value.
fn strings(value: &str) -> Vec<String> {
    value.split('"').skip(1).step_by(2).map(str::to_owned).collect()
}

fn cargo(text: &str, nested: bool) -> Vec<String> {
    let entries = toml_sections(text);
    let get = |section: &str, key: &str| entries.iter().find(|(s, k, _)| s == section && k == key).map(|(_, _, value)| value.as_str());
    let mut parts = Vec::new();
    if let Some(name) = get("package", "name") {
        parts.push(format!("package {}", name.trim_matches('"')));
    }
    if let Some(members) = get("workspace", "members") {
        parts.push(format!("workspace of {}", named(&strings(members))));
    }
    let bins: Vec<String> =
        entries.iter().filter(|(s, k, _)| s == "bin" && k == "name").map(|(_, _, v)| v.trim_matches('"').to_owned()).collect();
    if !bins.is_empty() {
        parts.push(format!("binaries {}", named(&bins)));
    }
    if !nested {
        parts.push("test: cargo test".into());
    }
    parts
}

fn node(text: &str, dir: &Path, nested: bool) -> Vec<String> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return vec!["unreadable JSON".into()] };
    let has = |name: &str| dir.join(name).is_file();
    let manager = if has("pnpm-lock.yaml") {
        "pnpm"
    } else if has("yarn.lock") {
        "yarn"
    } else if has("bun.lockb") || has("bun.lock") {
        "bun"
    } else {
        "npm"
    };
    let mut parts = Vec::new();
    if let Some(name) = json.get("name").and_then(|name| name.as_str()) {
        parts.push(format!("package {name}"));
    }
    if let Some(workspaces) = json.get("workspaces").and_then(|list| list.as_array()) {
        let list: Vec<String> = workspaces.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect();
        parts.push(format!("workspaces {}", named(&list)));
    }
    // By name: a map's key order depends on serde_json's `preserve_order`,
    // which any crate in the build can turn on.
    let scripts = json.get("scripts").and_then(|scripts| scripts.as_object()).map(|scripts| {
        let mut scripts: Vec<_> = scripts.iter().collect();
        scripts.sort_by_key(|(name, _)| *name);
        scripts
    });
    if nested {
        if let Some(scripts) = scripts {
            parts.push(format!("scripts {}", named(&scripts.iter().map(|(name, _)| (*name).clone()).collect::<Vec<_>>())));
        }
        return parts;
    }
    if let Some(scripts) = scripts {
        let shown: Vec<String> = scripts
            .iter()
            .map(|(name, command)| {
                let command = command.as_str().unwrap_or_default();
                let mut short: String = command.chars().take(60).collect();
                if short.len() < command.len() {
                    short.push('…');
                }
                format!("{name} (`{short}`)")
            })
            .collect();
        parts.push(format!("scripts {}", named(&shown)));
        if scripts.iter().any(|(name, _)| *name == "test") {
            let run = if manager == "bun" { "bun run test".to_owned() } else { format!("{manager} test") };
            parts.push(format!("test: {run}"));
        }
    }
    parts.push(format!("package manager {manager}"));
    parts
}

fn pyproject(text: &str, dir: &Path, nested: bool) -> Vec<String> {
    let entries = toml_sections(text);
    let mut parts = Vec::new();
    let name = entries.iter().find(|(s, k, _)| (s == "project" || s == "tool.poetry") && k == "name");
    if let Some((_, _, name)) = name {
        parts.push(format!("package {}", name.trim_matches('"')));
    }
    let scripts: Vec<String> =
        entries.iter().filter(|(s, _, _)| s == "project.scripts" || s == "tool.poetry.scripts").map(|(_, k, _)| k.clone()).collect();
    if !scripts.is_empty() {
        parts.push(format!("scripts {}", named(&scripts)));
    }
    if nested {
        return parts;
    }
    let runner = if dir.join("uv.lock").is_file() {
        "uv run "
    } else if dir.join("poetry.lock").is_file() {
        "poetry run "
    } else {
        ""
    };
    if text.contains("pytest") {
        parts.push(format!("test: {runner}pytest"));
    }
    parts
}

fn cmake(text: &str, nested: bool) -> Vec<String> {
    // ASCII lowering keeps byte offsets, so `text` slices where `lower` matched.
    let lower = text.to_ascii_lowercase();
    let call_args = |command: &str| -> Vec<String> {
        lower
            .match_indices(command)
            .filter(|(at, _)| *at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric() && lower.as_bytes()[at - 1] != b'_')
            .filter_map(|(at, _)| text[at + command.len()..].split(|c: char| c.is_whitespace() || c == ')').find(|word| !word.is_empty()))
            .map(str::to_owned)
            .collect()
    };
    let mut parts = Vec::new();
    if let Some(project) = call_args("project(").first() {
        parts.push(format!("project {project}"));
    }
    let targets: Vec<String> = call_args("add_executable(").into_iter().chain(call_args("add_library(")).collect();
    if !targets.is_empty() {
        parts.push(format!("targets {}", named(&targets)));
    }
    if !nested && (lower.contains("enable_testing") || lower.contains("add_test")) {
        parts.push("test: ctest (in the build folder)".into());
    }
    parts
}

fn make(text: &str) -> Vec<String> {
    let targets: Vec<String> = text
        .lines()
        .filter(|line| !line.starts_with(['\t', ' ', '.', '#']))
        .filter_map(|line| line.split_once(':').filter(|(_, rest)| !rest.starts_with('=')).map(|(name, _)| name.trim()))
        .filter(|name| !name.is_empty() && !name.contains(['$', '%', '=', ' ', '/']))
        .map(str::to_owned)
        .collect();
    let mut parts = Vec::new();
    if !targets.is_empty() {
        parts.push(format!("targets {}", named(&targets)));
    }
    if targets.iter().any(|target| target == "test" || target == "check") {
        let target = if targets.iter().any(|target| target == "test") { "test" } else { "check" };
        parts.push(format!("test: make {target}"));
    }
    parts
}

// ===== toolchains =====

/// The programs the manifests' ecosystems run with, in order, once each.
fn toolchains(manifests: &[Manifest], root: &Path) -> Vec<&'static str> {
    let mut wanted: Vec<&'static str> = Vec::new();
    for manifest in manifests {
        let tools: &[&'static str] = match manifest.kind {
            Kind::Cargo => &["cargo", "rustc"],
            Kind::Node => {
                let has = |name: &str| root.join(name).is_file();
                if has("pnpm-lock.yaml") {
                    &["node", "pnpm"]
                } else if has("yarn.lock") {
                    &["node", "yarn"]
                } else if has("bun.lockb") || has("bun.lock") {
                    &["bun"]
                } else {
                    &["node", "npm"]
                }
            }
            Kind::Python if root.join("uv.lock").is_file() => &["python", "uv"],
            Kind::Python => &["python", "pip"],
            Kind::CMake => &["cmake", "ninja"],
            Kind::Go => &["go"],
            Kind::Make => &["make"],
            Kind::Maven => &["mvn", "java"],
            Kind::Gradle => &["java"],
            Kind::Ruby => &["ruby", "bundle"],
            Kind::Dotnet => &["dotnet"],
            Kind::Deno => &["deno"],
            Kind::Other => &[],
        };
        for tool in tools {
            if !wanted.contains(tool) {
                wanted.push(tool);
            }
        }
    }
    wanted
}

/// Whether `PATH` holds a program named `name` (`python` also as
/// `python3`, `py`).
fn on_path(name: &str) -> bool {
    let names: &[&str] = if name == "python" { &["python", "python3", "py"] } else { &[name] };
    names.iter().any(|name| dove_os::paths::which(name).is_some())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::session::testing::TempDir;

    fn project(files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new();
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn cargo_found(name: &str) -> bool {
        matches!(name, "cargo" | "rustc" | "node")
    }

    /// The installed toolchains as a test sees them.
    fn none_installed() -> Option<String> {
        None
    }

    /// Every greenfield run spent its first step on version checks: an
    /// empty folder's digest says what is installed.
    #[test]
    fn an_empty_folder_is_one_line_and_the_installed_toolchains() {
        let dir = project(&[]);
        let text = digest_with(dir.path(), BUDGET_TOKENS, &cargo_found, &none_installed);
        assert_eq!(text, "<project-digest>The project folder is empty: a new project.</project-digest>");
        assert!(is_digest(&text));
        // Hidden files alone (a fresh `git init`) leave it empty.
        let dir = project(&[(".git/HEAD", "ref: refs/heads/main\n")]);
        let installed = || Some("Toolchains on PATH: cargo 1.89.0, node 22.11.0; not found: go.".to_owned());
        let text = digest_with(dir.path(), BUDGET_TOKENS, &cargo_found, &installed);
        assert_eq!(
            text,
            "<project-digest>The project folder is empty (a git repository): a new project.\n\
             Toolchains on PATH: cargo 1.89.0, node 22.11.0; not found: go.</project-digest>"
        );
    }

    #[test]
    fn manifests_toolchains_git_and_tree() {
        let dir = project(&[
            (".git/HEAD", "ref: refs/heads/main\n"),
            (".gitignore", "secret/\n"),
            ("Cargo.toml", "[workspace]\nmembers = [\n  \"crates/core\",\n  \"crates/cli\",\n]\n"),
            ("crates/core/Cargo.toml", "[package]\nname = \"core\"\n"),
            ("crates/core/src/lib.rs", ""),
            ("web/package.json", r#"{ "name": "web", "scripts": { "test": "vitest run" } }"#),
            ("package.json", r#"{ "name": "tools", "scripts": { "test": "vitest run", "build": "vite build" } }"#),
            ("pnpm-lock.yaml", ""),
            ("README.md", "# hi\n"),
            ("target/debug/x", ""),
            ("secret/key", ""),
        ]);
        let text = digest_with(dir.path(), BUDGET_TOKENS, &cargo_found, &none_installed);
        let expected = "<project-digest>
The project folder when this session started (it doesn't follow later changes); explore only what it leaves out.
Git: a git repository, on branch main.
Manifests:
- Cargo.toml: workspace of crates/core, crates/cli; test: cargo test
- package.json: package tools; scripts build (`vite build`), test (`vitest run`); test: pnpm test; package manager pnpm
- web/package.json: package web; scripts test
Toolchains on PATH: cargo, rustc, node; not found: pnpm
Files, two levels (hidden and gitignored entries left out; not listed: target/):
crates/ (1 entry)
  core/
web/ (1 entry)
  package.json
Cargo.toml
package.json
pnpm-lock.yaml
README.md
</project-digest>";
        assert_eq!(text, expected);
    }

    #[test]
    fn the_budget_keeps_the_most_telling_items() {
        let mut files: Vec<(String, String)> = vec![("Cargo.toml".into(), "[package]\nname = \"big\"\n".into())];
        for n in 0..300 {
            files.push((format!("src/module_{n:03}.rs"), String::new()));
        }
        for dir in 0..30 {
            for n in 0..20 {
                files.push((format!("dir_{dir:02}/file_{n:02}.rs"), String::new()));
            }
        }
        let refs: Vec<(&str, &str)> = files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
        let dir = project(&refs);
        let text = digest_with(dir.path(), BUDGET_TOKENS, &cargo_found, &none_installed);
        let total: usize = text.lines().map(tokens).sum();
        assert!(total <= BUDGET_TOKENS, "{total} tokens");
        // The manifest and toolchains, every top-level entry, then the
        // first of what each folder holds; the count says what wasn't listed.
        assert!(text.contains("- Cargo.toml: package big; test: cargo test"), "{text}");
        assert!(text.contains("Toolchains on PATH: cargo, rustc\n"), "{text}");
        assert!(text.contains("\nsrc/ (300 entries)\n"), "{text}");
        assert!(text.contains("  module_000.rs"), "{text}");
        assert!(!text.contains("module_299.rs"), "{text}");
        for dir in 0..30 {
            assert!(text.contains(&format!("\ndir_{dir:02}/ (20 entries)\n  file_00.rs\n")), "{text}");
        }
        // A small budget still has the essentials.
        let small = digest_with(dir.path(), 120, &cargo_found, &none_installed);
        assert!(small.lines().map(tokens).sum::<usize>() <= 120, "{small}");
        assert!(small.contains("- Cargo.toml") && small.contains("Toolchains"), "{small}");
    }
}
