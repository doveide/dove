//! cargo: `cargo test` (libtest), or cargo-nextest when it is installed.
//!
//! Discovery builds the test binaries (`cargo test --no-run`, whose JSON
//! messages name each binary's package, target and crate root, and carry
//! the compile errors), then asks each binary for its tests (`--list`), or
//! nextest for all of them (`cargo nextest list`); rustdoc lists the doc
//! tests. Runs parse libtest's pretty output (`test grid::x ... FAILED` and
//! the `failures:` blocks with the panic, `left`/`right` and captured
//! output) or nextest's status lines (`FAIL [   0.004s] kestrel grid::x`)
//! with the captured output that follows a failure.
//!
//! Ids are the package, the target (`lib`, `bin/tool`, `test/api`,
//! `example/demo`, `bench/speed` or `doc`) and the test path, separated by
//! `\u{1f}`.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use dove_build::{BuildEvent, Severity, Tool};
use regex::Regex;
use serde::Deserialize;

use crate::{
    Command, DebugTarget, Discovery, Failure, Kind, Location, OutputParser, Outcome, Progress, Project, RunPlan, Selection,
    TestCase, TestEvent, TestResult, TestRunner,
};

pub struct CargoRunner;

/// Separates an id's package, target and test path.
const SEP: char = '\u{1f}';
/// cargo's JSON messages, with rustc's rendered diagnostics for the log.
const MESSAGE_FORMAT: &str = "--message-format=json-diagnostic-rendered-ansi";
/// `base_args` of a project run through cargo-nextest.
const NEXTEST: &str = "nextest";
/// Keeps a command line well under Windows' 32K limit.
const MAX_COMMAND_LEN: usize = 24_000;

impl TestRunner for CargoRunner {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Cargo]
    }

    fn detect(&self, dirs: &[PathBuf]) -> Vec<Project> {
        let mut tools: Option<Option<(PathBuf, bool)>> = None;
        let mut projects = Vec::new();
        for dir in dirs {
            let Ok(manifest) = std::fs::read_to_string(dir.join("Cargo.toml")) else {
                continue;
            };
            let tool = tools.get_or_insert_with(|| {
                dove_os::paths::find_program("cargo").map(|cargo| (cargo, dove_os::paths::find_program("cargo-nextest").is_some()))
            });
            let Some((cargo, nextest)) = tool.clone() else {
                return Vec::new();
            };
            let name = package_name_in(&manifest).map_or_else(|| folder_name(dir), str::to_owned);
            projects.push(Project {
                kind: Kind::Cargo,
                root: dir.clone(),
                name,
                label: if nextest { "cargo nextest" } else { Kind::Cargo.label() },
                program: cargo,
                base_args: if nextest { vec![NEXTEST.to_owned()] } else { Vec::new() },
                custom: None,
            });
        }
        projects
    }

    fn discover(&self, project: &Project) -> Result<Discovery, String> {
        self.discover_reporting(project, &|_| {})
    }

    fn discover_reporting(&self, project: &Project, progress: &(dyn Fn(Progress<'_>) + Sync)) -> Result<Discovery, String> {
        let root = &project.root;
        let workspace = workspace_root(root);
        progress(Progress::Line(&shown_build_command(project)));
        // Every unit cargo builds (or finds fresh) says `compiler-artifact`.
        let mut done = 0;
        let build = crate::output_lines(
            &build_command(project, None).args(dove_build::CARGO_PROGRESS),
            &mut |line| {
                if line.contains("\"reason\":\"compiler-artifact\"") {
                    done += 1;
                    progress(Progress::Built(done));
                }
            },
            &|line| match dove_build::cargo_progress_bar(line) {
                Some((done, total)) => progress(Progress::Bar { done, total }),
                None => progress(Progress::Line(status_line(line, &workspace))),
            },
        )?;
        let built = parse_build(&build.stdout, root);
        if built.binaries.is_empty() && built.diagnostics.is_empty() && !build.success {
            return Err(tail(&build.stderr));
        }
        let mut sources = Sources::default();
        let mut cases = Vec::new();
        if nextest(project) {
            let list = Command::new(&project.program, root)
                .args(["nextest", "list"])
                .args(scope(root))
                .args(["--message-format", "json"]);
            let listed = crate::output(&list)?;
            if !listed.success && built.diagnostics.is_empty() {
                return Err(tail(&listed.stderr));
            }
            if listed.success {
                for (target, path) in parse_nextest_list(&listed.stdout, &built.artifacts)? {
                    cases.push(case(&target, &path, &workspace, &mut sources));
                }
            }
        } else {
            let lists: Vec<String> = std::thread::scope(|scope| {
                let handles: Vec<_> = built
                    .binaries
                    .iter()
                    .map(|(target, exe)| {
                        scope.spawn(move || {
                            let list = Command::new(exe, &target.dir).args(["--list", "--format", "terse"]);
                            crate::output(&list).map(|out| out.stdout).unwrap_or_default()
                        })
                    })
                    .collect();
                handles.into_iter().map(|handle| handle.join().unwrap_or_default()).collect()
            });
            for ((target, _), list) in built.binaries.iter().zip(&lists) {
                for path in parse_list(list) {
                    cases.push(case(target, path, &workspace, &mut sources));
                }
            }
        }
        if build.success && built.artifacts.has_doctests {
            let doc = Command::new(&project.program, root)
                .arg("test")
                .args(scope(root))
                .args(["--doc", "--", "--list", "--format", "terse"]);
            if let Ok(listed) = crate::output(&doc) {
                for path in parse_list(&listed.stdout) {
                    if let Some(target) = built.artifacts.doc_target(path, &workspace) {
                        cases.push(case(&target, path, &workspace, &mut sources));
                    }
                }
            }
        }
        let untested = untested(&built.binaries, &cases);
        Ok(Discovery {
            cases,
            diagnostics: built.diagnostics,
            untested,
        })
    }

    fn plan(&self, project: &Project, selection: Selection<'_>) -> Result<RunPlan, String> {
        let root = &project.root;
        let nextest = nextest(project);
        let mut steps = Vec::new();
        let mut modes = Vec::new();
        if nextest {
            steps.push(build_command(project, None));
            modes.push(Mode::Build);
        }
        match selection {
            Selection::All => {
                if nextest {
                    steps.push(nextest_command(project));
                    modes.push(Mode::Nextest);
                    if has_library(root) {
                        steps.push(cargo_test(project).args(scope(root)).args(["--doc", "--no-fail-fast", MESSAGE_FORMAT]));
                        modes.push(Mode::Libtest);
                    }
                } else {
                    steps.push(cargo_test(project).args(scope(root)).args(["--no-fail-fast", MESSAGE_FORMAT]));
                    modes.push(Mode::Libtest);
                }
            }
            Selection::Cases(cases) => {
                let mut groups: Vec<(&str, &str, Vec<&str>)> = Vec::new();
                for case in cases {
                    let (package, key, path) =
                        split_id(&case.id).ok_or_else(|| format!("{} is not a cargo test id", case.id))?;
                    match groups.iter_mut().find(|(p, k, _)| *p == package && *k == key) {
                        Some((_, _, paths)) => paths.push(path),
                        None => groups.push((package, key, vec![path])),
                    }
                }
                let mut filters = Vec::new();
                let mut libtest = Vec::new();
                for (package, key, paths) in &groups {
                    if nextest && *key != "doc" {
                        let binary = binary_id(package, key);
                        filters.extend(paths.iter().map(|path| format!("binary_id(={binary}) & test(={path})")));
                        continue;
                    }
                    let base = cargo_test(project)
                        .args(["-p", package])
                        .args(target_flags(key))
                        .args(["--no-fail-fast", MESSAGE_FORMAT, "--", "--exact"]);
                    for chunk in chunks(paths, base.args.iter().map(String::len).sum()) {
                        libtest.push(base.clone().args(chunk));
                    }
                }
                if !filters.is_empty() {
                    let base = nextest_command(project);
                    let used = base.args.iter().map(String::len).sum();
                    let filters: Vec<&str> = filters.iter().map(String::as_str).collect();
                    // Nextest runs the union of its `-E` filtersets.
                    for chunk in chunks(&filters, used) {
                        steps.push(base.clone().args(chunk.into_iter().flat_map(|filter| ["-E", filter])));
                        modes.push(Mode::Nextest);
                    }
                }
                modes.extend(std::iter::repeat_n(Mode::Libtest, libtest.len()));
                steps.extend(libtest);
            }
        }
        Ok(RunPlan {
            steps,
            parser: Box::new(CargoParser::new(root, modes)),
        })
    }

    fn plan_package(&self, project: &Project, package: &str) -> Result<RunPlan, String> {
        // libtest for one package, doc tests included: its output reads the
        // same whether or not nextest is installed.
        let step = cargo_test(project).args(["-p", package, "--no-fail-fast", MESSAGE_FORMAT]);
        Ok(RunPlan {
            steps: vec![step],
            parser: Box::new(CargoParser::new(&project.root, vec![Mode::Libtest])),
        })
    }

    fn package_of(&self, project: &Project, file: &Path) -> Option<String> {
        file.ancestors().skip(1).take_while(|dir| dir.starts_with(&project.root)).find_map(|dir| {
            let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
            package_name_in(&manifest).map(str::to_owned)
        })
    }

    fn debug(&self, project: &Project, case: &TestCase) -> Result<Command, String> {
        let (binary, path) = test_binary(project, case)?;
        native_debugger(&binary.exe, &[path, "--exact", "--nocapture"], &binary.target.dir)
    }

    fn debug_target(&self, project: &Project, case: &TestCase) -> Result<DebugTarget, String> {
        let (binary, path) = test_binary(project, case)?;
        Ok(native_target(&binary, path, &project.program))
    }
}

/// A built test binary, with what cargo tells the tests it runs about their
/// package.
struct Binary {
    target: Target,
    exe: PathBuf,
    crate_name: String,
    version: String,
}

/// Build the test binary `case` is in (`cargo test --no-run` for its
/// package and target); the binary and the test's path.
fn test_binary<'a>(project: &Project, case: &'a TestCase) -> Result<(Binary, &'a str), String> {
    let (package, key, path) = split_id(&case.id).ok_or_else(|| format!("{} is not a cargo test id", case.id))?;
    if key == "doc" {
        return Err("doc tests are compiled by rustdoc as they run, so they can't be debugged".into());
    }
    let build = crate::output(&build_command(project, Some((package, key))))?;
    let built = parse_build(&build.stdout, &project.root);
    let Some((target, exe)) = built
        .binaries
        .into_iter()
        .find(|(target, _)| target.package == package && target.key == key)
    else {
        let reason = built
            .diagnostics
            .first()
            .map_or_else(|| tail(&build.stderr), |diagnostic| diagnostic.message.clone());
        return Err(format!("could not build the test binary for {package} ({key}): {reason}"));
    };
    let (crate_name, version) = built
        .artifacts
        .crates
        .get(&format!("{package}{SEP}{key}"))
        .cloned()
        .unwrap_or_default();
    Ok((
        Binary {
            target,
            exe,
            crate_name,
            version,
        },
        path,
    ))
}

/// The test at `path` of `binary` for a debug adapter, with the variables
/// `cargo test` sets for the binaries it runs.
fn native_target(binary: &Binary, path: &str, cargo: &Path) -> DebugTarget {
    let dir = &binary.target.dir;
    let mut env = vec![
        ("CARGO".to_owned(), cargo.to_string_lossy().into_owned()),
        ("CARGO_MANIFEST_DIR".to_owned(), dir.to_string_lossy().into_owned()),
        ("CARGO_MANIFEST_PATH".to_owned(), dir.join("Cargo.toml").to_string_lossy().into_owned()),
        ("CARGO_PKG_NAME".to_owned(), binary.target.package.clone()),
    ];
    if !binary.crate_name.is_empty() {
        env.push(("CARGO_CRATE_NAME".to_owned(), binary.crate_name.replace('-', "_")));
    }
    if !binary.version.is_empty() {
        env.push(("CARGO_PKG_VERSION".to_owned(), binary.version.clone()));
        let (release, pre) = binary.version.split_once('-').unwrap_or((&binary.version, ""));
        let mut parts = release.split('+').next().unwrap_or(release).split('.');
        for name in ["CARGO_PKG_VERSION_MAJOR", "CARGO_PKG_VERSION_MINOR", "CARGO_PKG_VERSION_PATCH"] {
            env.push((name.to_owned(), parts.next().unwrap_or("0").to_owned()));
        }
        env.push(("CARGO_PKG_VERSION_PRE".to_owned(), pre.split('+').next().unwrap_or("").to_owned()));
    }
    DebugTarget::Native {
        program: binary.exe.clone(),
        args: vec![path.to_owned(), "--exact".to_owned(), "--nocapture".to_owned()],
        cwd: dir.clone(),
        env,
    }
}

/// A command that runs `exe args…` in `cwd` under lldb or gdb, stopped
/// before the program starts.
pub(crate) fn native_debugger(exe: &Path, args: &[&str], cwd: &Path) -> Result<Command, String> {
    let exe = exe.to_string_lossy();
    if let Some(lldb) = dove_os::paths::find_program("lldb") {
        return Ok(Command::new(lldb, cwd).arg("--").arg(exe).args(args.iter().copied()));
    }
    if let Some(gdb) = dove_os::paths::find_program("gdb") {
        return Ok(Command::new(gdb, cwd).arg("--args").arg(exe).args(args.iter().copied()));
    }
    Err("no debugger found: install lldb (LLVM) or gdb".into())
}

fn nextest(project: &Project) -> bool {
    project.base_args.first().is_some_and(|arg| arg == NEXTEST)
}

fn cargo_test(project: &Project) -> Command {
    Command::new(&project.program, &project.root).arg("test")
}

/// `cargo test --no-run` for the project, or for one package's target.
fn build_command(project: &Project, target: Option<(&str, &str)>) -> Command {
    let command = cargo_test(project);
    let command = match target {
        Some((package, key)) => command.args(["-p", package]).args(target_flags(key)),
        None => command.args(scope(&project.root)),
    };
    command.args(["--no-run", MESSAGE_FORMAT])
}

/// The discovery's build as one would type it, for its log: `$ cargo test
/// --no-run`, without the JSON format dove reads, and without
/// `--workspace` at a virtual manifest, whose `cargo test` already builds
/// every member.
fn shown_build_command(project: &Project) -> String {
    let program = project.program.file_stem().unwrap_or(project.program.as_os_str()).to_string_lossy();
    let manifest = std::fs::read_to_string(project.root.join("Cargo.toml")).unwrap_or_default();
    let whole = scope(&project.root).filter(|_| manifest.lines().any(|line| line.trim() == "[package]"));
    let mut words = vec![program.into_owned(), "test".to_owned()];
    words.extend(whole.map(str::to_owned));
    words.push("--no-run".to_owned());
    format!("$ {}", words.join(" "))
}

/// One of cargo's status lines for the discovery's log, without the folder
/// of a package of the workspace: `   Compiling dove-git v0.1.0
/// (C:\code\dove\crates\dove-git)` reads `   Compiling dove-git v0.1.0`.
fn status_line<'a>(line: &'a str, workspace: &Path) -> &'a str {
    if let Some(inner) = line.strip_suffix(')')
        && let Some(at) = inner.rfind(" (")
        && Path::new(&inner[at + 2..]).starts_with(workspace)
    {
        return &line[..at];
    }
    line
}

fn nextest_command(project: &Project) -> Command {
    Command::new(&project.program, &project.root)
        .args(["nextest", "run"])
        .args(scope(&project.root))
        .args([
            "--no-fail-fast",
            "--color",
            "never",
            "--status-level",
            "skip",
            "--final-status-level",
            "none",
            "--failure-output",
            "immediate",
        ])
}

/// `--workspace` when `root` is a workspace's root, so every member's tests
/// run (a lone package's are the default).
fn scope(root: &Path) -> Option<&'static str> {
    is_workspace(root).then_some("--workspace")
}

fn is_workspace(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("Cargo.toml")).is_ok_and(|manifest| manifest.lines().any(|line| line.trim() == "[workspace]"))
}

/// The folder rustc names files relative to: the nearest workspace root at
/// or above `dir`, else `dir`.
fn workspace_root(dir: &Path) -> PathBuf {
    dir.ancestors().find(|dir| is_workspace(dir)).unwrap_or(dir).to_path_buf()
}

/// Whether the project has a library (so `cargo test --doc` has something
/// to test): its own, or a member's up to two folders down.
fn has_library(root: &Path) -> bool {
    if root.join("src").join("lib.rs").is_file() {
        return true;
    }
    if !is_workspace(root) {
        return false;
    }
    let children = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.file_name() != "target")
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default()
    };
    children(root).iter().any(|dir| {
        dir.join("src").join("lib.rs").is_file() || children(dir).iter().any(|dir| dir.join("src").join("lib.rs").is_file())
    })
}

/// `[package] name` in a manifest.
fn package_name_in(manifest: &str) -> Option<&str> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package
            && let Some(value) = line.strip_prefix("name").map(str::trim_start).and_then(|rest| rest.strip_prefix('='))
        {
            return Some(value.trim().trim_matches(['"', '\'']));
        }
    }
    None
}

fn folder_name(dir: &Path) -> String {
    dir.file_name().map_or_else(|| dir.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// The packages with a test binary built and no test listed, in build
/// order.
fn untested(binaries: &[(Target, PathBuf)], cases: &[TestCase]) -> Vec<String> {
    let tested: HashSet<&str> = cases.iter().map(|case| case.package.as_str()).collect();
    let mut untested: Vec<String> = Vec::new();
    for (target, _) in binaries {
        if !tested.contains(target.package.as_str()) && !untested.contains(&target.package) {
            untested.push(target.package.clone());
        }
    }
    untested
}

/// The last lines of a failed command's stderr, as its error.
fn tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(8)..].join("\n");
    if tail.is_empty() { "cargo failed without saying why".into() } else { tail }
}

/// `cargo test` flags that pick one target.
fn target_flags(key: &str) -> Vec<&str> {
    match key.split_once('/') {
        Some((kind, name)) => vec![
            match kind {
                "bin" => "--bin",
                "example" => "--example",
                "bench" => "--bench",
                _ => "--test",
            },
            name,
        ],
        None if key == "doc" => vec!["--doc"],
        None => vec!["--lib"],
    }
}

/// Nextest's binary id for a target: `kestrel`, `kestrel::api`,
/// `kestrel::bin/tool`.
fn binary_id(package: &str, key: &str) -> String {
    match key {
        "lib" => package.to_owned(),
        _ => match key.strip_prefix("test/") {
            Some(name) => format!("{package}::{name}"),
            None => format!("{package}::{key}"),
        },
    }
}

/// The package and target key a nextest binary id names.
fn split_binary_id(id: &str) -> (&str, String) {
    match id.split_once("::") {
        Some((package, rest)) if rest.contains('/') => (package, rest.to_owned()),
        Some((package, rest)) => (package, format!("test/{rest}")),
        None => (id, "lib".to_owned()),
    }
}

fn split_id(id: &str) -> Option<(&str, &str, &str)> {
    let mut parts = id.splitn(3, SEP);
    Some((parts.next()?, parts.next()?, parts.next()?))
}

/// `items` split so that each chunk (with `used` characters of command line
/// already spent) stays under [`MAX_COMMAND_LEN`].
fn chunks<'a>(items: &[&'a str], used: usize) -> Vec<Vec<&'a str>> {
    let mut chunks: Vec<Vec<&str>> = Vec::new();
    let mut len = used;
    for item in items {
        let cost = item.len() + 4;
        match chunks.last_mut() {
            Some(chunk) if len + cost <= MAX_COMMAND_LEN => chunk.push(item),
            _ => {
                chunks.push(vec![item]);
                len = used;
            }
        }
        len += cost;
    }
    chunks
}

/// A target whose tests run: a package's lib, bin, integration test,
/// example or bench, or its doc tests.
#[derive(Clone, Debug, PartialEq)]
struct Target {
    package: String,
    /// The package's folder.
    dir: PathBuf,
    /// `lib`, `bin/tool`, `test/api`, `example/demo`, `bench/speed`, `doc`.
    key: String,
    /// The crate root (`src/lib.rs`); none for doc tests.
    src: Option<PathBuf>,
}

impl Target {
    fn id(&self, path: &str) -> String {
        format!("{}{SEP}{}{SEP}{path}", self.package, self.key)
    }

    /// The tree's module level for a test at `path`.
    fn module(&self, path: &str) -> String {
        let prefix = path.rsplit_once("::").map_or("", |(prefix, _)| prefix);
        let label = match self.key.split_once('/') {
            Some(("test", name)) => name.to_owned(),
            Some((kind, name)) => format!("{name} ({kind})"),
            None => return prefix.to_owned(),
        };
        if prefix.is_empty() { label } else { format!("{label}::{prefix}") }
    }
}

/// What the explorer lists for the test at `path` of `target`.
fn case(target: &Target, path: &str, workspace: &Path, sources: &mut Sources) -> TestCase {
    if target.key == "doc" {
        let (name, location) = doc_test(path, workspace);
        return TestCase {
            id: target.id(path),
            package: target.package.clone(),
            module: "doc".into(),
            name: name.to_owned(),
            location,
        };
    }
    TestCase {
        id: target.id(path),
        package: target.package.clone(),
        module: target.module(path),
        name: path.to_owned(),
        location: target.src.as_deref().and_then(|src| sources.locate(src, path)),
    }
}

/// A doc test's name (`add (line 8)`) and location, out of rustdoc's
/// `kestrel\src\lib.rs - add (line 8)` (the file relative to the
/// workspace).
fn doc_test<'a>(path: &'a str, workspace: &Path) -> (&'a str, Option<Location>) {
    let Some((file, name)) = path.split_once(" - ") else {
        return (path, None);
    };
    let line = name
        .rsplit_once("(line ")
        .and_then(|(_, rest)| rest.split(')').next())
        .and_then(|line| line.parse().ok())
        .unwrap_or(0);
    (name, Some(Location::new(crate::resolve(workspace, file), line, 0)))
}

/// Source files read while locating tests.
#[derive(Default)]
struct Sources {
    files: HashMap<PathBuf, Option<String>>,
}

impl Sources {
    fn text(&mut self, path: &Path) -> Option<&str> {
        self.files
            .entry(path.to_path_buf())
            .or_insert_with(|| std::fs::read_to_string(path).ok())
            .as_deref()
    }

    /// Where `fn <last segment>` of the test at `path` is, following its
    /// module path from the crate root `src` (`grid` → `grid.rs` or
    /// `grid/mod.rs`; inline modules stay in their file). Best effort: the
    /// file alone (line 0) when the function isn't found there.
    fn locate(&mut self, src: &Path, path: &str) -> Option<Location> {
        let mut segments: Vec<&str> = path.split("::").collect();
        let function = segments.pop()?;
        let mut file = src.to_path_buf();
        let mut dir = src.parent()?.to_path_buf();
        let mut inline = Vec::new();
        for segment in segments {
            if inline.is_empty() {
                let flat = dir.join(format!("{segment}.rs"));
                let nested = dir.join(segment).join("mod.rs");
                if flat.is_file() || nested.is_file() {
                    file = if flat.is_file() { flat } else { nested };
                    dir = dir.join(segment);
                    continue;
                }
            }
            inline.push(segment);
        }
        let Some(text) = self.text(&file) else {
            return Some(Location::new(file, 0, 0));
        };
        let mut from = 0;
        for module in inline {
            if let Some(at) = find_item(text, from, "mod", module) {
                from = at;
            }
        }
        let found = find_item(text, from, "fn", function).or_else(|| find_item(text, 0, "fn", function));
        let (line, col) = found.map_or((0, 0), |at| line_col(text, at));
        Some(Location::new(file, line, col))
    }
}

/// The byte offset of `<keyword> <name>` (whole words) in `text` from `from`.
fn find_item(text: &str, from: usize, keyword: &str, name: &str) -> Option<usize> {
    let pattern = format!("{keyword} {name}");
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut start = from;
    while let Some(found) = text.get(start..)?.find(&pattern) {
        let at = start + found;
        let end = at + pattern.len();
        let before = text[..at].chars().next_back();
        let after = text[end..].chars().next();
        if !before.is_some_and(ident) && !after.is_some_and(ident) {
            return Some(at);
        }
        start = end;
    }
    None
}

/// 1-based line and column of byte offset `at`.
fn line_col(text: &str, at: usize) -> (u32, u32) {
    let before = &text[..at];
    let line = before.matches('\n').count() + 1;
    let col = at - before.rfind('\n').map_or(0, |newline| newline + 1) + 1;
    (line as u32, col as u32)
}

/// Libtest's `--list --format terse` lines (`grid::x: test`), without the
/// benches.
fn parse_list(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| line.trim_end().strip_suffix(": test"))
}

/// One of cargo's JSON messages (the fields runners need).
#[derive(Deserialize)]
struct Message {
    reason: String,
    #[serde(default)]
    package_id: String,
    manifest_path: Option<PathBuf>,
    target: Option<MessageTarget>,
    profile: Option<Profile>,
    executable: Option<PathBuf>,
}

#[derive(Deserialize)]
struct MessageTarget {
    kind: Vec<String>,
    name: String,
    src_path: PathBuf,
    #[serde(default)]
    doctest: bool,
}

#[derive(Deserialize)]
struct Profile {
    test: bool,
}

/// The package name in a package id: `path+file:///…/kestrel#0.1.0`,
/// `path+file:///…/dir#name@0.1.0`, or (before cargo 1.77) `name 0.1.0 (…)`.
fn package_name(id: &str) -> &str {
    match id.rsplit_once('#') {
        Some((_, fragment)) if fragment.contains('@') => fragment.split('@').next().unwrap_or(fragment),
        Some((url, _)) => url.rsplit('/').next().unwrap_or(url),
        None => id.split_whitespace().next().unwrap_or(id),
    }
}

/// The version in a package id (`…#0.1.0`, `…#name@0.1.0`, `name 0.1.0 (…)`).
fn package_version(id: &str) -> &str {
    match id.rsplit_once('#') {
        Some((_, fragment)) => fragment.rsplit('@').next().unwrap_or(fragment),
        None => id.split_whitespace().nth(1).unwrap_or_default(),
    }
}

/// What cargo's artifact messages say about the targets it built.
#[derive(Default)]
struct Artifacts {
    /// Every target, by `package\u{1f}key`.
    targets: HashMap<String, Target>,
    /// Test binaries' targets, by executable file name.
    binaries: HashMap<String, String>,
    /// Libraries' packages and folders, by crate name (`Doc-tests kestrel`).
    libraries: HashMap<String, (String, PathBuf)>,
    /// Each target's crate name and its package's version, by
    /// `package\u{1f}key`.
    crates: HashMap<String, (String, String)>,
    has_doctests: bool,
}

impl Artifacts {
    /// Note a `compiler-artifact` message; the test binary it built, if it
    /// is one.
    fn add(&mut self, message: Message) -> Option<(Target, PathBuf)> {
        let target = message.target?;
        let kind = target.kind.first().map_or("lib", String::as_str);
        let key = match kind {
            "bin" | "test" | "example" | "bench" => format!("{kind}/{}", target.name),
            _ => "lib".to_owned(),
        };
        let package = package_name(&message.package_id).to_owned();
        let dir = message
            .manifest_path
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(|| target.src_path.clone(), Path::to_path_buf);
        if key == "lib" {
            self.has_doctests |= target.doctest;
            self.libraries.insert(target.name.clone(), (package.clone(), dir.clone()));
        }
        let entry = Target {
            package,
            dir,
            key,
            src: Some(target.src_path),
        };
        let id = format!("{}{SEP}{}", entry.package, entry.key);
        let version = package_version(&message.package_id).to_owned();
        self.crates.insert(id.clone(), (target.name, version));
        self.targets.insert(id.clone(), entry.clone());
        let exe = message.executable.filter(|_| message.profile.is_some_and(|profile| profile.test))?;
        let file = exe.file_name()?.to_string_lossy().to_ascii_lowercase();
        self.binaries.insert(file, id);
        Some((entry, exe))
    }

    fn target(&self, package: &str, key: &str) -> Option<&Target> {
        self.targets.get(&format!("{package}{SEP}{key}"))
    }

    /// The doc-test target of the package whose folder holds the doc test
    /// `kestrel\src\lib.rs - add (line 8)`.
    fn doc_target(&self, path: &str, workspace: &Path) -> Option<Target> {
        let file = crate::resolve(workspace, path.split(" - ").next()?);
        self.libraries
            .values()
            .filter(|(_, dir)| file.starts_with(dir))
            .max_by_key(|(_, dir)| dir.as_os_str().len())
            .map(|(package, dir)| doc_target(package, dir))
    }
}

fn doc_target(package: &str, dir: &Path) -> Target {
    Target {
        package: package.to_owned(),
        dir: dir.to_path_buf(),
        key: "doc".into(),
        src: None,
    }
}

/// What `cargo test --no-run` built.
struct Built {
    artifacts: Artifacts,
    /// The test binaries, in build order.
    binaries: Vec<(Target, PathBuf)>,
    /// The errors that kept some from building.
    diagnostics: Vec<dove_build::Diagnostic>,
}

fn parse_build(stdout: &str, root: &Path) -> Built {
    let mut artifacts = Artifacts::default();
    let mut binaries = Vec::new();
    let mut diagnostics = Vec::new();
    let mut parser = dove_build::Parser::new(Tool::Cargo, root);
    let mut events = Vec::new();
    for line in stdout.lines() {
        match serde_json::from_str::<Message>(line) {
            Ok(message) if message.reason == "compiler-artifact" => {
                binaries.extend(artifacts.add(message));
                continue;
            }
            Ok(message) if message.reason != "compiler-message" => continue,
            _ => {}
        }
        parser.line(line, &mut events);
    }
    parser.finish(&mut events);
    for event in events {
        if let BuildEvent::Diagnostic(diagnostic) = event
            && diagnostic.severity == Severity::Error
            && !diagnostics.contains(&diagnostic)
        {
            diagnostics.push(diagnostic);
        }
    }
    Built {
        artifacts,
        binaries,
        diagnostics,
    }
}

/// `cargo nextest list --message-format json`.
#[derive(Deserialize)]
struct NextestList {
    #[serde(rename = "rust-suites")]
    suites: std::collections::BTreeMap<String, NextestSuite>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct NextestSuite {
    binary_id: String,
    binary_path: PathBuf,
    cwd: PathBuf,
    #[serde(default)]
    testcases: std::collections::BTreeMap<String, serde_json::Value>,
}

/// The tests nextest listed, with their targets (from `artifacts` when
/// cargo said where the crate root is).
fn parse_nextest_list(json: &str, artifacts: &Artifacts) -> Result<Vec<(Target, String)>, String> {
    let list: NextestList =
        serde_json::from_str(json).map_err(|err| format!("could not read `cargo nextest list`: {err}"))?;
    let mut tests = Vec::new();
    for suite in list.suites.into_values() {
        let (package, key) = split_binary_id(&suite.binary_id);
        let by_exe = suite
            .binary_path
            .file_name()
            .and_then(|file| artifacts.binaries.get(&file.to_string_lossy().to_ascii_lowercase()))
            .and_then(|id| artifacts.targets.get(id));
        let target = by_exe.or_else(|| artifacts.target(package, &key)).cloned().unwrap_or(Target {
            package: package.to_owned(),
            dir: suite.cwd.clone(),
            key,
            src: None,
        });
        tests.extend(suite.testcases.into_keys().map(|name| (target.clone(), name)));
    }
    Ok(tests)
}

/// What a plan's step prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// `cargo test --no-run`: JSON messages and cargo's status lines.
    Build,
    /// `cargo test`: JSON messages, then libtest's pretty output per binary.
    Libtest,
    /// `cargo nextest run`.
    Nextest,
}

/// A nextest status line: `PASS [   0.004s] ( 1/10) kestrel grid::x` (the
/// counter since 0.9.108), `SKIP [         ] kestrel grid::y`.
static NEXTEST_STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*([A-Z][A-Z0-9 +/-]*?)\s+\[\s*>?([0-9.]+)?s?\s*\]\s+(?:\([^)]*\)\s+)?(\S+)\s+(.+?)\s*$")
        .expect("valid regex")
});

/// Older nextest's `START             kestrel grid::x`, without brackets.
static NEXTEST_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*START\s+(?:\([^)]*\)\s+)?(\S+)\s+(.+?)\s*$").expect("valid regex")
});

/// A failed test still collecting its failure and output.
struct Pending {
    path: String,
    result: TestResult,
}

/// Turns `cargo test` and `cargo nextest run` output into events.
struct CargoParser {
    modes: Vec<Mode>,
    mode: Mode,
    workspace: PathBuf,
    root: PathBuf,
    diagnostics: dove_build::Parser,
    build: Vec<BuildEvent>,
    artifacts: Artifacts,
    /// The binary libtest is running.
    current: Option<Target>,
    /// Ids already reported as discovered this run.
    seen: HashSet<String>,
    sources: Sources,
    /// libtest: failed tests waiting for their `---- path stdout ----` block.
    failed: Vec<Pending>,
    /// libtest: in the `failures:` section; its closing name list is skipped.
    failures: Section,
    /// The block of captured output being read: libtest's failure block or
    /// what nextest prints after a failed test.
    block: Option<(Pending, Vec<String>)>,
    /// nextest: the captured output is indented by four spaces.
    indented: bool,
    /// nextest: past the summary, where status lines repeat.
    summary: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Results,
    Blocks,
    Names,
}

impl CargoParser {
    fn new(root: &Path, modes: Vec<Mode>) -> Self {
        let mode = modes.first().copied().unwrap_or(Mode::Libtest);
        Self {
            modes,
            mode,
            workspace: workspace_root(root),
            root: root.to_path_buf(),
            diagnostics: dove_build::Parser::new(Tool::Cargo, root),
            build: Vec::new(),
            artifacts: Artifacts::default(),
            current: None,
            seen: HashSet::new(),
            sources: Sources::default(),
            failed: Vec::new(),
            failures: Section::Results,
            block: None,
            indented: false,
            summary: false,
        }
    }

    fn finished(&mut self, target: &Target, path: &str, result: TestResult, out: &mut Vec<TestEvent>) {
        if self.seen.insert(result.id.clone()) {
            let case = case(target, path, &self.workspace, &mut self.sources);
            out.push(TestEvent::Discovered(case));
        }
        out.push(TestEvent::Finished(result));
    }

    /// Report a failed test with what its block said.
    fn fail(&mut self, pending: Pending, block: &[String], out: &mut Vec<TestEvent>) {
        let Pending { path, mut result } = pending;
        let target = self.target_of(&result.id);
        let bases = [self.workspace.as_path(), target.dir.as_path()];
        let (failure, output) = parse_failure(block, &bases);
        result.failure = Some(failure);
        result.output = output;
        self.finished(&target, &path, result, out);
    }

    fn target_of(&self, id: &str) -> Target {
        let (package, key, _) = split_id(id).unwrap_or((id, "lib", ""));
        if key == "doc" {
            let dir = self
                .artifacts
                .libraries
                .values()
                .find(|(name, _)| name == package)
                .map_or_else(|| self.root.clone(), |(_, dir)| dir.clone());
            return doc_target(package, &dir);
        }
        self.artifacts.target(package, key).cloned().unwrap_or_else(|| Target {
            package: package.to_owned(),
            dir: self.root.clone(),
            key: key.to_owned(),
            src: None,
        })
    }

    /// Report what is still waiting: the open block and failures that never
    /// got one.
    fn flush(&mut self, out: &mut Vec<TestEvent>) {
        if let Some((pending, lines)) = self.block.take() {
            self.fail(pending, &lines, out);
        }
        for pending in std::mem::take(&mut self.failed) {
            self.fail(pending, &[], out);
        }
        self.failures = Section::Results;
    }

    fn cargo_message(&mut self, line: &str, out: &mut Vec<TestEvent>) -> bool {
        let Ok(message) = serde_json::from_str::<Message>(line) else {
            return false;
        };
        match message.reason.as_str() {
            "compiler-artifact" => {
                self.artifacts.add(message);
            }
            "compiler-message" => {
                self.diagnostics.line(line, &mut self.build);
                for event in self.build.drain(..) {
                    match event {
                        BuildEvent::Line(text) => out.push(TestEvent::Line(text)),
                        BuildEvent::Diagnostic(diagnostic) => out.push(TestEvent::Diagnostic(diagnostic)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn libtest(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Running ") {
            self.flush(out);
            self.current = Some(self.running(rest));
            return;
        }
        if let Some(name) = trimmed.strip_prefix("Doc-tests ") {
            self.flush(out);
            let (package, dir) = self
                .artifacts
                .libraries
                .get(name)
                .cloned()
                .unwrap_or_else(|| (name.replace('_', "-"), self.root.clone()));
            self.current = Some(doc_target(&package, &dir));
            return;
        }
        match self.failures {
            Section::Blocks => {
                if let Some(path) = block_header(line) {
                    if let Some((pending, lines)) = self.block.take() {
                        self.fail(pending, &lines, out);
                    }
                    if let Some(at) = self.failed.iter().position(|pending| pending.path == path) {
                        self.block = Some((self.failed.remove(at), Vec::new()));
                    }
                    return;
                }
                if line == "failures:" {
                    if let Some((pending, lines)) = self.block.take() {
                        self.fail(pending, &lines, out);
                    }
                    self.failures = Section::Names;
                    return;
                }
                if !trimmed.starts_with("test result: ") {
                    if let Some((_, lines)) = &mut self.block {
                        lines.push(line.to_owned());
                    }
                    return;
                }
            }
            Section::Names if !trimmed.starts_with("test result: ") => return,
            _ => {}
        }
        if trimmed.starts_with("test result: ") {
            self.flush(out);
        } else if line == "failures:" {
            self.failures = Section::Blocks;
        } else if let Some(count) = trimmed
            .strip_prefix("running ")
            .and_then(|rest| rest.strip_suffix(" tests").or_else(|| rest.strip_suffix(" test")))
            .and_then(|count| count.parse().ok())
        {
            out.push(TestEvent::Plan { count });
        } else if let Some((path, status)) = trimmed.strip_prefix("test ").and_then(|rest| rest.rsplit_once(" ... ")) {
            let outcome = match status {
                "ok" => Outcome::Passed,
                "FAILED" => Outcome::Failed,
                status if status.starts_with("ignored") => Outcome::Skipped,
                _ => return,
            };
            let target = self.current.clone().unwrap_or_else(|| self.step_target());
            let result = TestResult::new(target.id(path), outcome);
            if outcome == Outcome::Failed {
                self.failed.push(Pending {
                    path: path.to_owned(),
                    result,
                });
            } else {
                self.finished(&target, path, result, out);
            }
        }
    }

    /// The target a `Running unittests src\lib.rs (target\debug\deps\kestrel-1a2b.exe)`
    /// line names.
    fn running(&self, rest: &str) -> Target {
        let exe = rest
            .rsplit_once('(')
            .map_or(rest, |(_, exe)| exe.trim_end_matches(')'))
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if let Some(target) = self.artifacts.binaries.get(&exe).and_then(|id| self.artifacts.targets.get(id)) {
            return target.clone();
        }
        // No artifact message for it: guess from the line.
        let stem = exe.rsplit_once('-').map_or(exe.as_str(), |(stem, _)| stem);
        let source = rest.split(" (").next().unwrap_or_default().trim_start_matches("unittests ");
        let key = if source.ends_with("lib.rs") {
            "lib".to_owned()
        } else if source.starts_with("tests") {
            format!("test/{stem}")
        } else {
            format!("bin/{stem}")
        };
        Target {
            package: stem.to_owned(),
            dir: self.root.clone(),
            key,
            src: None,
        }
    }

    /// The target a step was planned for, when libtest's output didn't say.
    fn step_target(&self) -> Target {
        Target {
            package: String::new(),
            dir: self.root.clone(),
            key: "lib".into(),
            src: None,
        }
    }

    fn nextest(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        let plain = dove_build::ansi::strip(line);
        let trimmed = plain.trim();
        if trimmed.starts_with("Summary [") {
            self.flush(out);
            self.summary = true;
            return;
        }
        if trimmed.len() >= 3 && trimmed.chars().all(|c| c == '─' || c == '-') {
            self.flush(out);
            return;
        }
        if let Some(count) = trimmed
            .strip_prefix("Starting ")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|count| count.parse().ok())
        {
            out.push(TestEvent::Plan { count });
            return;
        }
        fn text<'h>(found: Option<regex::Match<'h>>) -> &'h str {
            found.map_or("", |found| found.as_str())
        }
        let status = NEXTEST_STATUS
            .captures(&plain)
            .map(|found| (text(found.get(1)), found.get(2).map(|m| m.as_str()), text(found.get(3)), text(found.get(4))))
            .or_else(|| {
                NEXTEST_START
                    .captures(&plain)
                    .map(|found| ("START", None, text(found.get(1)), text(found.get(2))))
            });
        if let Some((word, seconds, binary, path)) = status {
            if self.summary || word.starts_with("SETUP") {
                return;
            }
            self.flush(out);
            let (package, key) = split_binary_id(binary);
            let target = self.artifacts.target(package, &key).cloned().unwrap_or_else(|| Target {
                package: package.to_owned(),
                dir: self.root.clone(),
                key,
                src: None,
            });
            let id = target.id(path);
            if word.contains("START") {
                if self.seen.insert(id.clone()) {
                    out.push(TestEvent::Discovered(case(&target, path, &self.workspace, &mut self.sources)));
                }
                out.push(TestEvent::Started { id });
                return;
            }
            if word.contains("SLOW") || word.contains("TRMNTG") || word.contains("TERMINATING") {
                return;
            }
            let outcome = if word == "SKIP" {
                Outcome::Skipped
            } else if word.contains("PASS") || word == "LEAK" || word.starts_with("FLAKY") {
                Outcome::Passed
            } else {
                Outcome::Failed
            };
            let mut result = TestResult::new(id, outcome);
            result.duration = seconds.and_then(|seconds| seconds.parse().ok()).map(Duration::from_secs_f64);
            let pending = Pending {
                path: path.to_owned(),
                result,
            };
            if outcome == Outcome::Failed {
                self.block = Some((pending, Vec::new()));
            } else {
                self.finished(&target, &pending.path, pending.result, out);
            }
            return;
        }
        if self.block.is_none() {
            return;
        }
        if is_output_header(trimmed) {
            self.indented = plain.starts_with(' ');
            return;
        }
        let text = if self.indented { plain.strip_prefix("    ").unwrap_or(&plain) } else { &plain };
        if let Some((_, lines)) = &mut self.block {
            lines.push(text.to_owned());
        }
    }
}

/// `---- grid::x stdout ----`: the path of the test a libtest failure block
/// is about.
fn block_header(line: &str) -> Option<&str> {
    line.strip_prefix("---- ")?.strip_suffix(" stdout ----")
}

/// The headers above nextest's captured output: `--- STDOUT:   kestrel x ---`
/// (before 0.9.95) and `  stdout ───`, `── stderr ──` (since).
fn is_output_header(trimmed: &str) -> bool {
    let words = trimmed.trim_matches(|c: char| c == '─' || c == '-' || c.is_whitespace());
    let lower = words.to_ascii_lowercase();
    let named = ["stdout", "stderr", "output", "execfail"].iter().any(|name| lower.starts_with(name));
    named && words.len() != trimmed.len()
}

impl OutputParser for CargoParser {
    fn step(&mut self, index: usize, out: &mut Vec<TestEvent>) {
        self.flush(out);
        self.mode = self.modes.get(index).copied().unwrap_or(Mode::Libtest);
        self.current = None;
        self.summary = false;
    }

    fn line(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        if line.starts_with('{') && self.cargo_message(line, out) {
            return;
        }
        out.push(TestEvent::Line(line.to_owned()));
        match self.mode {
            Mode::Build => {}
            Mode::Libtest => self.libtest(line, out),
            Mode::Nextest => self.nextest(line, out),
        }
    }

    fn finish(&mut self, out: &mut Vec<TestEvent>) {
        self.flush(out);
        self.diagnostics.finish(&mut self.build);
        for event in self.build.drain(..) {
            if let BuildEvent::Diagnostic(diagnostic) = event {
                out.push(TestEvent::Diagnostic(diagnostic));
            }
        }
    }
}

/// A failed test's failure (panic message, `left`/`right`, location) and
/// captured output, out of its block of output.
fn parse_failure(lines: &[String], bases: &[&Path]) -> (Failure, Vec<String>) {
    let mut failure = Failure::default();
    let mut output = Vec::new();
    let mut index = 0;
    let mut found = false;
    while index < lines.len() {
        let line = lines[index].as_str();
        let Some((location, inline)) = (!found).then(|| panic_line(line)).flatten() else {
            output.push(line.to_owned());
            index += 1;
            continue;
        };
        found = true;
        index += 1;
        let mut message = Vec::new();
        // `panicked at 'message', src/lib.rs:5:9` (before Rust 1.73), where
        // the message may run on to a later line that ends with the location.
        let mut open = inline.is_some() && location.is_none();
        message.extend(inline.map(str::to_owned));
        failure.location = location.and_then(|location| locate(location, bases));
        while let Some(line) = lines.get(index) {
            let trimmed = line.trim();
            if !open
                && (trimmed.starts_with("note: ")
                    || trimmed == "stack backtrace:"
                    || (trimmed.is_empty() && lines.get(index + 1).is_none_or(|next| next.trim().is_empty()))
                    || panic_line(line).is_some())
            {
                break;
            }
            index += 1;
            let mut text = line.as_str();
            if open
                && let Some((before, at)) = line.rsplit_once("', ")
                && let Some(location) = locate(at.trim(), bases)
            {
                failure.location = Some(location);
                text = before;
                open = false;
            }
            if let Some(value) = text.strip_prefix("  left: ") {
                failure.actual = Some(unquote(value, &mut message));
            } else if let Some(value) = text.strip_prefix(" right: ") {
                failure.expected = Some(unquote(value, &mut message));
            } else {
                message.push(text.to_owned());
            }
        }
        while message.last().is_some_and(|line| line.trim().is_empty()) {
            message.pop();
        }
        failure.message = message.join("\n");
        if lines.get(index).is_some_and(|line| line.trim().starts_with("note: run with `RUST_BACKTRACE")) {
            index += 1;
        }
    }
    while output.first().is_some_and(|line| line.trim().is_empty()) {
        output.remove(0);
    }
    while output.last().is_some_and(|line| line.trim().is_empty()) {
        output.pop();
    }
    if !found {
        failure.message = output
            .iter()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map_or_else(|| "test failed".to_owned(), |line| line.trim().to_owned());
    }
    (failure, output)
}

/// `thread 'x' (123) panicked at src/grid.rs:214:9:`: its location, and the
/// message when it is on the same line (Rust before 1.73: `panicked at
/// 'message', src/grid.rs:214:9`).
fn panic_line(line: &str) -> Option<(Option<&str>, Option<&str>)> {
    let rest = line.strip_prefix("thread '")?;
    let (_, rest) = rest.split_once(" panicked at ")?;
    if let Some(quoted) = rest.strip_prefix('\'') {
        return Some(match quoted.rsplit_once("', ") {
            Some((message, location)) => (Some(location.trim()), Some(message)),
            None => (None, Some(quoted.trim_end_matches('\''))),
        });
    }
    Some((Some(rest.trim().trim_end_matches(':')), None))
}

/// A `file:line:col` location, resolved against the first base it exists
/// under (rustc names files relative to the workspace).
fn locate(location: &str, bases: &[&Path]) -> Option<Location> {
    let mut parts = location.rsplitn(3, ':');
    let col = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    let file = parts.next()?;
    let candidates = bases.iter().map(|base| crate::resolve(base, file));
    let path = candidates
        .clone()
        .find(|path| path.is_file())
        .or_else(|| candidates.into_iter().next())?;
    Some(Location::new(path, line, col))
}

/// A `left`/`right` value: as is, or (before Rust 1.73) out of backticks,
/// where the message may follow it (`` `10000`: lost lines ``).
fn unquote(value: &str, message: &mut Vec<String>) -> String {
    let Some(quoted) = value.strip_prefix('`') else {
        return value.to_owned();
    };
    let Some((inner, after)) = quoted.rsplit_once('`') else {
        return quoted.to_owned();
    };
    if let Some(text) = after.strip_prefix(": ") {
        message.push(text.to_owned());
    }
    inner.to_owned()
}

#[cfg(test)]
mod tests {
    //! The cargo fixtures are real: a two-crate workspace (`kestrel`,
    //! `crates/falcon`) built and tested with cargo 1.9x on Windows. The
    //! nextest ones are hand-written after nextest's documented output
    //! (cargo-nextest isn't installed here): `nextest_list.json` follows
    //! `nextest-metadata`'s list summary, `nextest_run_old.txt` the output
    //! before 0.9.95 (`--- STDOUT: … ---` headers), `nextest_run.txt` the
    //! current one (indented output under `  stdout ───`, counters).

    use super::*;

    #[test]
    fn status_lines_drop_the_folder_of_the_workspaces_own_packages() {
        let root = workspace();
        // Cargo names the package's folder with this OS's separators.
        let own = format!("   Compiling falcon v0.1.0 ({})", root.join("crates").join("falcon").display());
        assert_eq!(status_line(&own, &root), "   Compiling falcon v0.1.0");
        // A dependency from elsewhere keeps where it came from.
        let other = r"   Compiling shared v0.2.0 (C:\Users\dev\shared)";
        assert_eq!(status_line(other, &root), other);
        let finished = "    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.20s";
        assert_eq!(status_line(finished, &root), finished);
    }

    const WORKSPACE: &str = r"C:\Users\dev\AppData\Local\Temp\dt-native\cargo\ws";

    fn workspace() -> PathBuf {
        PathBuf::from(WORKSPACE)
    }

    fn parse(parser: &mut CargoParser, steps: &[&str]) -> Vec<TestEvent> {
        let mut out = Vec::new();
        for (index, text) in steps.iter().enumerate() {
            parser.step(index, &mut out);
            for line in text.lines() {
                parser.line(line, &mut out);
            }
        }
        parser.finish(&mut out);
        out
    }

    fn results(events: &[TestEvent]) -> Vec<&TestResult> {
        events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Finished(result) => Some(result),
                _ => None,
            })
            .collect()
    }

    fn result<'a>(events: &'a [TestEvent], id: &str) -> &'a TestResult {
        results(events)
            .into_iter()
            .find(|result| result.id == id)
            .unwrap_or_else(|| panic!("no result for {id:?}"))
    }

    fn id(package: &str, key: &str, path: &str) -> String {
        format!("{package}{SEP}{key}{SEP}{path}")
    }

    #[test]
    fn build_messages_name_the_test_binaries() {
        let built = parse_build(include_str!("../../fixtures/cargo/no_run.jsonl"), &workspace());
        let targets: Vec<(&str, &str)> =
            built.binaries.iter().map(|(target, _)| (target.package.as_str(), target.key.as_str())).collect();
        assert_eq!(targets, [("kestrel", "bin/tool"), ("kestrel", "lib"), ("falcon", "lib"), ("kestrel", "test/api")]);
        let (lib, exe) = &built.binaries[1];
        // The package folder is the parent of cargo's `C:\…\Cargo.toml`,
        // which only Windows reads as a path of folders.
        #[cfg(windows)]
        assert_eq!(lib.dir, workspace().join("kestrel"));
        assert_eq!(lib.src.as_deref(), Some(PathBuf::from(format!(r"{WORKSPACE}\kestrel\src\lib.rs")).as_path()));
        assert!(exe.to_string_lossy().ends_with(".exe"));
        assert!(built.artifacts.has_doctests);
        assert!(built.diagnostics.is_empty());
    }

    #[test]
    fn list_and_doc_tests_become_cases() {
        let built = parse_build(include_str!("../../fixtures/cargo/no_run.jsonl"), &workspace());
        let mut sources = Sources::default();
        let lib = &built.binaries[1].0;
        let cases: Vec<TestCase> = parse_list(include_str!("../../fixtures/cargo/list_kestrel_lib.txt"))
            .map(|path| case(lib, path, &workspace(), &mut sources))
            .collect();
        assert_eq!(cases.len(), 7);
        let scrollback = &cases[2];
        assert_eq!(scrollback.id, id("kestrel", "lib", "grid::tests::resize_keeps_scrollback"));
        assert_eq!(scrollback.package, "kestrel");
        assert_eq!(scrollback.module, "grid::tests");
        assert_eq!(scrollback.name, "grid::tests::resize_keeps_scrollback");
        assert_eq!(cases[6].module, "");

        let doc: Vec<TestCase> = parse_list(include_str!("../../fixtures/cargo/list_doc.txt"))
            .filter_map(|path| {
                let target = built.artifacts.doc_target(path, &workspace())?;
                Some(case(&target, path, &workspace(), &mut sources))
            })
            .collect();
        assert_eq!(doc.len(), 2);
        // Doc tests belong to the package whose folder holds them: folders
        // of `C:\…` paths only exist on Windows.
        #[cfg(windows)]
        assert_eq!(doc[0].id, id("falcon", "doc", r"crates\falcon\src\lib.rs - double (line 3)"));
        assert_eq!((doc[0].module.as_str(), doc[0].name.as_str()), ("doc", "double (line 3)"));
        let location = doc[1].location.as_ref().expect("doc test location");
        assert_eq!(location.path, workspace().join(r"kestrel\src\lib.rs"));
        assert_eq!(location.line, 8);
    }

    #[test]
    fn modules_for_other_targets() {
        let target = |key: &str| Target {
            package: "kestrel".into(),
            dir: workspace(),
            key: key.into(),
            src: None,
        };
        assert_eq!(target("test/api").module("adds_through_api"), "api");
        assert_eq!(target("test/api").module("helpers::adds"), "api::helpers");
        assert_eq!(target("bin/tool").module("tests::tool_works"), "tool (bin)::tests");
    }

    #[test]
    fn locates_tests_in_module_files() {
        let dir = std::env::temp_dir().join(format!("dove-tests-cargo-locate-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src").join("grid")).expect("scratch folder");
        std::fs::write(dir.join("src").join("lib.rs"), "mod grid;\nmod parse;\n\n#[test]\nfn top() {}\n").expect("lib.rs");
        std::fs::write(
            dir.join("src").join("grid").join("mod.rs"),
            "fn resize() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn resize() {}\n}\n",
        )
        .expect("grid/mod.rs");
        std::fs::write(dir.join("src").join("parse.rs"), "mod tests {\n    fn words_and_more() {}\n    fn words() {}\n}\n")
            .expect("parse.rs");
        let mut sources = Sources::default();
        let src = dir.join("src").join("lib.rs");
        let at = |path: &str, sources: &mut Sources| sources.locate(&src, path).map(|l| (l.path, l.line, l.col));
        assert_eq!(at("top", &mut sources), Some((src.clone(), 5, 1)));
        // The inline `mod tests` comes after a same-named function.
        let grid = dir.join("src").join("grid").join("mod.rs");
        let parse = dir.join("src").join("parse.rs");
        assert_eq!(at("grid::tests::resize", &mut sources), Some((grid, 6, 5)));
        assert_eq!(at("parse::tests::words", &mut sources), Some((parse.clone(), 3, 5)));
        assert_eq!(at("parse::tests::gone", &mut sources), Some((parse, 0, 0)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn libtest_run_of_a_workspace() {
        let mut parser = CargoParser::new(&workspace(), vec![Mode::Libtest]);
        let events = parse(&mut parser, &[include_str!("../../fixtures/cargo/run_all.txt")]);
        let plans: Vec<u32> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Plan { count } => Some(*count),
                _ => None,
            })
            .collect();
        assert_eq!(plans, [1, 7, 1, 2, 1, 1]);
        assert_eq!(results(&events).len(), 13);
        assert!(events.iter().all(|event| !matches!(event, TestEvent::Diagnostic(_))));

        assert_eq!(result(&events, &id("falcon", "lib", "tests::doubles")).outcome, Outcome::Passed);
        assert_eq!(result(&events, &id("kestrel", "lib", "grid::tests::resize_huge")).outcome, Outcome::Skipped);
        // Libtest's `Running … (target\debug\deps\tool-….exe)` lines name the
        // binaries cargo reported at `C:\…`: their file names (and so their
        // targets) only come out of those paths on Windows.
        #[cfg(windows)]
        {
            assert_eq!(result(&events, &id("kestrel", "bin/tool", "tests::tool_works")).outcome, Outcome::Passed);
            assert_eq!(result(&events, &id("kestrel", "test/api", "adds_through_api")).outcome, Outcome::Passed);
        }
        let doc = result(&events, &id("kestrel", "doc", r"kestrel\src\lib.rs - add (line 8)"));
        assert_eq!(doc.outcome, Outcome::Passed);
        assert_eq!(doc.duration, None);

        let scrollback = result(&events, &id("kestrel", "lib", "grid::tests::resize_keeps_scrollback"));
        assert_eq!(scrollback.outcome, Outcome::Failed);
        let failure = scrollback.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "assertion `left == right` failed: scrollback lost lines on shrink");
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        let location = failure.location.as_ref().expect("location");
        assert_eq!(location.path, workspace().join(r"kestrel\src\grid\mod.rs"));
        assert_eq!((location.line, location.col), (12, 9));
        assert_eq!(scrollback.output, ["resizing to 80x24"]);

        let words = result(&events, &id("kestrel", "lib", "parse::tests::rejects_words"));
        let failure = words.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "not a number: ParseIntError { kind: InvalidDigit }");
        assert_eq!(failure.expected, None);
        assert_eq!(words.output, ["parsing a word"]);

        #[cfg(windows)]
        {
            let api = result(&events, &id("kestrel", "test/api", "api_fails"));
            let failure = api.failure.as_ref().expect("failure");
            assert_eq!(failure.message, "assertion `left != right` failed");
            assert_eq!(failure.location.as_ref().map(|l| l.line), Some(8));
            assert!(api.output.is_empty());
        }

        // Every test is announced (with its target's details) before its result.
        let discovered: Vec<&TestCase> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Discovered(case) => Some(case),
                _ => None,
            })
            .collect();
        assert_eq!(discovered.len(), 13);
        #[cfg(windows)]
        {
            let tool = discovered.iter().find(|case| case.id == id("kestrel", "bin/tool", "tests::tool_works"));
            assert_eq!(tool.map(|case| case.module.as_str()), Some("tool (bin)::tests"));
        }
        let lines = events.iter().filter(|event| matches!(event, TestEvent::Line(_))).count();
        let json = include_str!("../../fixtures/cargo/run_all.txt").lines().filter(|line| line.starts_with('{')).count();
        assert_eq!(lines, include_str!("../../fixtures/cargo/run_all.txt").lines().count() - json);
    }

    #[test]
    fn compile_errors_during_a_run() {
        let mut parser = CargoParser::new(&workspace(), vec![Mode::Libtest]);
        let events = parse(&mut parser, &[include_str!("../../fixtures/cargo/run_compile_error.txt")]);
        let diagnostics: Vec<&dove_build::Diagnostic> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Diagnostic(diagnostic) => Some(diagnostic),
                _ => None,
            })
            .collect();
        let error = diagnostics.iter().find(|d| d.severity == Severity::Error).expect("an error");
        assert_eq!(error.line, 20);
        assert!(error.path.as_deref().is_some_and(|path| path.ends_with(r"crates\falcon\src\lib.rs")));
        assert!(events.iter().any(|event| matches!(event, TestEvent::Line(line) if line.contains("mismatched types"))));
        assert!(results(&events).is_empty());
    }

    #[test]
    fn older_panic_format() {
        let block: Vec<String> = [
            "loading",
            "thread 'grid::shrinks' panicked at 'assertion failed: `(left == right)`",
            "  left: `9976`,",
            " right: `10000`: scrollback lost lines', src/grid.rs:214:9",
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
        ]
        .map(str::to_owned)
        .into();
        // The message runs on to the line that ends with `', file:line:col`.
        let base = workspace();
        let (failure, output) = parse_failure(&block, &[base.as_path()]);
        assert_eq!(output, ["loading"]);
        assert_eq!(failure.message, "assertion failed: `(left == right)`\nscrollback lost lines");
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        assert_eq!(failure.location, Some(Location::new(base.join("src/grid.rs"), 214, 9)));
        let single: Vec<String> = ["thread 'main' panicked at 'boom', src/lib.rs:5:9".to_owned()].into();
        let (failure, _) = parse_failure(&single, &[base.as_path()]);
        assert_eq!(failure.message, "boom");
        assert_eq!(failure.location, Some(Location::new(base.join("src/lib.rs"), 5, 9)));
    }

    #[test]
    fn nextest_list_becomes_cases() {
        let built = parse_build(include_str!("../../fixtures/cargo/no_run.jsonl"), &workspace());
        let tests = parse_nextest_list(include_str!("../../fixtures/cargo/nextest_list.json"), &built.artifacts)
            .expect("list parses");
        let mut sources = Sources::default();
        let cases: Vec<TestCase> =
            tests.iter().map(|(target, path)| case(target, path, &workspace(), &mut sources)).collect();
        assert_eq!(cases.len(), 11);
        let ids: Vec<&str> = cases.iter().map(|case| case.id.as_str()).collect();
        assert!(ids.contains(&id("kestrel", "test/api", "api_fails").as_str()));
        assert!(ids.contains(&id("kestrel", "bin/tool", "tests::tool_works").as_str()));
        let api = cases.iter().find(|case| case.id == id("kestrel", "test/api", "api_fails")).expect("api_fails");
        assert_eq!(api.module, "api");
        // The crate root comes from cargo's artifacts, so the test's file is known.
        assert_eq!(
            api.location.as_ref().map(|l| l.path.clone()),
            Some(PathBuf::from(format!(r"{WORKSPACE}\kestrel\tests\api.rs")))
        );
    }

    #[test]
    fn nextest_run_current_format() {
        let mut parser = CargoParser::new(&workspace(), vec![Mode::Build, Mode::Nextest]);
        let events = parse(
            &mut parser,
            &[
                include_str!("../../fixtures/cargo/no_run.jsonl"),
                include_str!("../../fixtures/cargo/nextest_run.txt"),
            ],
        );
        assert!(matches!(events.iter().find(|e| matches!(e, TestEvent::Plan { .. })), Some(TestEvent::Plan { count: 10 })));
        assert_eq!(results(&events).len(), 11);
        let grows = result(&events, &id("kestrel", "lib", "grid::tests::resize_grows"));
        assert_eq!(grows.outcome, Outcome::Passed);
        assert_eq!(grows.duration, Some(Duration::from_millis(4)));
        let huge = result(&events, &id("kestrel", "lib", "grid::tests::resize_huge"));
        assert_eq!((huge.outcome, huge.duration), (Outcome::Skipped, None));
        let scrollback = result(&events, &id("kestrel", "lib", "grid::tests::resize_keeps_scrollback"));
        assert_eq!(scrollback.duration, Some(Duration::from_millis(6)));
        let failure = scrollback.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "assertion `left == right` failed: scrollback lost lines on shrink");
        assert_eq!((failure.actual.as_deref(), failure.expected.as_deref()), (Some("9976"), Some("10000")));
        assert_eq!(failure.location.as_ref().map(|l| (l.line, l.col)), Some((12, 9)));
        assert!(scrollback.output.contains(&"resizing to 80x24".to_owned()), "{:?}", scrollback.output);
        let api = result(&events, &id("kestrel", "test/api", "api_fails"));
        assert_eq!(api.outcome, Outcome::Failed);
        assert_eq!(api.failure.as_ref().map(|f| f.message.as_str()), Some("assertion `left != right` failed"));
        let tool = result(&events, &id("kestrel", "bin/tool", "tests::tool_works"));
        assert_eq!(tool.outcome, Outcome::Passed);
        // The summary repeats failures; they are reported once.
        let failed = results(&events).iter().filter(|r| r.outcome == Outcome::Failed).count();
        assert_eq!(failed, 4);
    }

    #[test]
    fn nextest_run_older_format() {
        let mut parser = CargoParser::new(&workspace(), vec![Mode::Nextest]);
        let events = parse(&mut parser, &[include_str!("../../fixtures/cargo/nextest_run_old.txt")]);
        assert_eq!(results(&events).len(), 4);
        let scrollback = result(&events, &id("kestrel", "lib", "grid::tests::resize_keeps_scrollback"));
        let failure = scrollback.failure.as_ref().expect("failure");
        assert_eq!((failure.actual.as_deref(), failure.expected.as_deref()), (Some("9976"), Some("10000")));
        assert!(scrollback.output.contains(&"resizing to 80x24".to_owned()));
        let started = events.iter().filter(|e| matches!(e, TestEvent::Started { .. })).count();
        assert_eq!(started, 4);
    }

    fn project(nextest: bool) -> Project {
        Project {
            kind: Kind::Cargo,
            root: workspace(),
            name: "ws".into(),
            label: "cargo test",
            program: "cargo".into(),
            base_args: if nextest { vec![NEXTEST.into()] } else { Vec::new() },
            custom: None,
        }
    }

    fn cases(ids: &[String]) -> Vec<TestCase> {
        ids.iter()
            .map(|id| TestCase {
                id: id.clone(),
                package: String::new(),
                module: String::new(),
                name: String::new(),
                location: None,
            })
            .collect()
    }

    #[test]
    fn one_package_runs_through_libtest_and_files_name_their_package() {
        for nextest in [false, true] {
            let plan = CargoRunner.plan_package(&project(nextest), "dove-git").expect("plan");
            let args: Vec<Vec<String>> = plan.steps.iter().map(|step| step.args.clone()).collect();
            assert_eq!(args, [["test", "-p", "dove-git", "--no-fail-fast", MESSAGE_FORMAT].map(str::to_owned).to_vec()]);
        }
        let root = std::env::temp_dir().join(format!("dove-tests-package-of-{}", std::process::id()));
        let member = root.join("crates").join("dove-git");
        std::fs::create_dir_all(member.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n").unwrap();
        std::fs::write(member.join("Cargo.toml"), "[package]\nname = \"dove-git\"\n").unwrap();
        let mut project = project(false);
        project.root = root.clone();
        assert_eq!(CargoRunner.package_of(&project, &member.join("src").join("gutter.rs")).as_deref(), Some("dove-git"));
        // The workspace's own files belong to no package, and nothing
        // above the project counts.
        assert_eq!(CargoRunner.package_of(&project, &root.join("build.rs")), None);
        project.root = member.join("src");
        assert_eq!(CargoRunner.package_of(&project, &member.join("src").join("gutter.rs")), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn packages_without_tests_are_named_once() {
        let target = |package: &str, key: &str| {
            (
                Target { package: package.into(), dir: workspace(), key: key.into(), src: None },
                PathBuf::new(),
            )
        };
        let binaries = [target("dove", "bin/dove"), target("dove-git", "lib"), target("dove-ui", "lib"), target("dove-ui", "test/tree")];
        let mut listed = cases(&[id("dove-git", "lib", "gutter::works")]);
        listed[0].package = "dove-git".into();
        assert_eq!(untested(&binaries, &listed), ["dove", "dove-ui"]);
    }

    #[test]
    fn plans_libtest_runs() {
        let runner = CargoRunner;
        let all = runner.plan(&project(false), Selection::All).expect("plan");
        assert_eq!(all.steps.len(), 1);
        assert_eq!(all.steps[0].args[0], "test");
        assert!(all.steps[0].args.contains(&"--no-fail-fast".to_owned()));
        assert!(all.steps[0].args.contains(&MESSAGE_FORMAT.to_owned()));

        let selected = cases(&[
            id("kestrel", "lib", "grid::tests::resize_grows"),
            id("kestrel", "test/api", "api_fails"),
            id("kestrel", "lib", "top_level_works"),
            id("kestrel", "doc", r"kestrel\src\lib.rs - add (line 8)"),
        ]);
        let plan = runner.plan(&project(false), Selection::Cases(&selected)).expect("plan");
        let args: Vec<Vec<String>> = plan.steps.iter().map(|step| step.args.clone()).collect();
        let expect = |tail: &[&str]| -> Vec<String> {
            let mut args: Vec<String> = ["test", "-p", "kestrel"].map(str::to_owned).into();
            args.extend(tail.iter().map(|arg| (*arg).to_owned()));
            args
        };
        assert_eq!(
            args,
            [
                expect(&["--lib", "--no-fail-fast", MESSAGE_FORMAT, "--", "--exact", "grid::tests::resize_grows", "top_level_works"]),
                expect(&["--test", "api", "--no-fail-fast", MESSAGE_FORMAT, "--", "--exact", "api_fails"]),
                expect(&["--doc", "--no-fail-fast", MESSAGE_FORMAT, "--", "--exact", r"kestrel\src\lib.rs - add (line 8)"]),
            ]
        );
    }

    #[test]
    fn plans_nextest_runs() {
        let runner = CargoRunner;
        let selected = cases(&[
            id("kestrel", "lib", "grid::tests::resize_grows"),
            id("kestrel", "test/api", "api_fails"),
            id("kestrel", "bin/tool", "tests::tool_works"),
        ]);
        let plan = runner.plan(&project(true), Selection::Cases(&selected)).expect("plan");
        assert_eq!(plan.steps.len(), 2);
        assert!(plan.steps[0].args.contains(&"--no-run".to_owned()));
        let run = &plan.steps[1].args;
        assert_eq!(&run[..2], ["nextest", "run"]);
        let filters: Vec<&str> = run
            .iter()
            .zip(run.iter().skip(1))
            .filter(|(flag, _)| *flag == "-E")
            .map(|(_, filter)| filter.as_str())
            .collect();
        assert_eq!(
            filters,
            [
                "binary_id(=kestrel) & test(=grid::tests::resize_grows)",
                "binary_id(=kestrel::api) & test(=api_fails)",
                "binary_id(=kestrel::bin/tool) & test(=tests::tool_works)",
            ]
        );
    }

    #[test]
    fn long_selections_are_split() {
        let names: Vec<String> = (0..3000).map(|n| format!("module::test_number_{n}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let chunks = chunks(&names, 100);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 3000);
        assert!(chunks.iter().all(|chunk| chunk.iter().map(|name| name.len() + 4).sum::<usize>() + 100 <= MAX_COMMAND_LEN));
    }

    #[test]
    fn debug_target_runs_the_test_binary() {
        let built = parse_build(include_str!("../../fixtures/cargo/no_run.jsonl"), &workspace());
        let (target, exe) = built
            .binaries
            .into_iter()
            .find(|(target, _)| target.key == "test/api")
            .expect("the api test binary");
        let dir = target.dir.clone();
        let (crate_name, version) = built.artifacts.crates[&format!("kestrel{SEP}test/api")].clone();
        let binary = Binary {
            target,
            exe,
            crate_name,
            version,
        };
        let DebugTarget::Native { program, args, cwd, env } = native_target(&binary, "api_fails", Path::new("cargo"))
        else {
            panic!("a native target");
        };
        assert_eq!(program, PathBuf::from(format!(r"{WORKSPACE}\target\debug\deps\api-0a1931bb78aab433.exe")));
        assert_eq!(args, ["api_fails", "--exact", "--nocapture"]);
        assert_eq!(cwd, dir);
        let var = |name: &str| env.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        // The package folder is the parent of cargo's `C:\…\Cargo.toml`,
        // which only Windows reads as a path of folders.
        #[cfg(windows)]
        {
            assert_eq!(dir, workspace().join("kestrel"));
            assert_eq!(var("CARGO_MANIFEST_DIR"), Some(format!(r"{WORKSPACE}\kestrel").as_str()));
        }
        assert_eq!(var("CARGO_PKG_NAME"), Some("kestrel"));
        assert_eq!(var("CARGO_CRATE_NAME"), Some("api"));
        assert_eq!(var("CARGO_PKG_VERSION"), Some("0.1.0"));
        assert_eq!(var("CARGO_PKG_VERSION_MINOR"), Some("1"));
        assert_eq!(var("CARGO_PKG_VERSION_PRE"), Some(""));
    }

    #[test]
    fn package_ids() {
        assert_eq!(package_name("path+file:///C:/ws/kestrel#0.1.0"), "kestrel");
        assert_eq!(package_name("path+file:///C:/ws/crates/bird#falcon@0.1.0"), "falcon");
        assert_eq!(package_name("kestrel 0.1.0 (path+file:///C:/ws/kestrel)"), "kestrel");
        assert_eq!(package_name_in("[workspace]\n\n[package]\nname = \"dove\"\n"), Some("dove"));
        assert_eq!(split_binary_id("kestrel::bin/tool"), ("kestrel", "bin/tool".to_owned()));
        assert_eq!(split_binary_id("kestrel::api"), ("kestrel", "test/api".to_owned()));
        assert_eq!(binary_id("kestrel", "test/api"), "kestrel::api");
    }
}
