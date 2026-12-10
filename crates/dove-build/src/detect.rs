//! Which build system a folder uses, and the commands that build, check and
//! test it.

use std::path::{Path, PathBuf};

use crate::{Scope, Target, Tool};

/// A build system dove knows how to drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum System {
    Cargo,
    /// A CMake project, with the build folder it was configured into (none
    /// yet: it is configured into `build/` first).
    CMake {
        build_dir: Option<PathBuf>,
    },
    /// A hand-written `build.ninja`.
    Ninja,
    Make,
    Go,
    /// A `package.json` with scripts, run with the package manager whose
    /// lockfile is there.
    Node {
        manager: &'static str,
        scripts: Vec<String>,
    },
}

/// What to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Job {
    Build,
    /// Type-check or lint without producing binaries, where the build
    /// system has that (cargo check, go vet); a build otherwise.
    Check,
    Test,
}

impl Job {
    pub fn label(self) -> &'static str {
        match self {
            Job::Build => "Build",
            Job::Check => "Check",
            Job::Test => "Test",
        }
    }
}

/// A folder and its build system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub root: PathBuf,
    pub system: System,
}

/// One command of a [`Plan`].
#[derive(Clone, Debug)]
pub struct Step {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The command as a user would type it.
    pub display: String,
    /// Whose output this is.
    pub tool: Tool,
    /// Variables set on top of dove's environment (an isolated agent's
    /// `CARGO_TARGET_DIR`).
    pub env: Vec<(String, String)>,
}

/// The commands for a [`Job`], run in order until one fails.
#[derive(Clone, Debug)]
pub struct Plan {
    pub job: Job,
    pub steps: Vec<Step>,
    /// The main command, for the header ("cmake --build build -j 16").
    pub command: String,
}

/// The build system of `root`, by the files it has. Cargo, CMake, ninja and
/// make are looked for before go and npm, since a native project may carry
/// a `package.json` for tooling.
pub fn detect(root: &Path) -> Option<Project> {
    let has = |name: &str| root.join(name).is_file();
    let system = if has("Cargo.toml") {
        System::Cargo
    } else if has("CMakeLists.txt") {
        System::CMake { build_dir: cmake_build_dir(root) }
    } else if has("build.ninja") {
        System::Ninja
    } else if has("Makefile") || has("makefile") || has("GNUmakefile") {
        System::Make
    } else if has("go.mod") {
        System::Go
    } else if has("package.json") {
        let scripts = package_scripts(&root.join("package.json"));
        if scripts.is_empty() {
            return None;
        }
        System::Node { manager: node_manager(root), scripts }
    } else {
        return None;
    };
    Some(Project { root: root.to_path_buf(), system })
}

/// A folder CMake already configured: `build/`, `build/<config>/`,
/// `cmake-build-debug/` or Visual Studio's `out/build/<preset>/`.
fn cmake_build_dir(root: &Path) -> Option<PathBuf> {
    cmake_build_dirs(root).into_iter().next()
}

/// Every folder CMake configured, in the order [`cmake_build_dir`] prefers
/// them: `build/`, `cmake-build-debug/`, `cmake-build-release/`, then the
/// folders under `build/` and `out/build/` (`debug` first, then by name).
pub(crate) fn cmake_build_dirs(root: &Path) -> Vec<PathBuf> {
    let configured = |dir: &Path| dir.join("CMakeCache.txt").is_file();
    let mut found: Vec<PathBuf> = ["build", "cmake-build-debug", "cmake-build-release"]
        .into_iter()
        .map(|name| root.join(name))
        .filter(|dir| configured(dir))
        .collect();
    for parent in ["build", "out/build"] {
        let Ok(entries) = std::fs::read_dir(root.join(parent)) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|dir| configured(dir)).collect();
        // `debug` before `release`, then by name, so the choice is stable.
        dirs.sort_by_key(|dir| {
            let name = dir.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase());
            (name.as_deref() != Some("debug"), name)
        });
        found.extend(dirs);
    }
    found
}

/// The value of `NAME:TYPE=value` in a `CMakeCache.txt`.
pub(crate) fn cmake_cache_value<'a>(cache: &'a str, name: &str) -> Option<&'a str> {
    cache.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.split(':').next() == Some(name)).then_some(value.trim_end())
    })
}

/// Whether a `CMakeCache.txt` is of a multi-config generator (Visual
/// Studio, Xcode, Ninja Multi-Config), which needs `--config`.
pub(crate) fn cmake_multi_config(cache: &str) -> bool {
    cmake_cache_value(cache, "CMAKE_GENERATOR")
        .is_some_and(|generator| generator.starts_with("Visual Studio") || generator == "Xcode" || generator == "Ninja Multi-Config")
}

fn package_scripts(manifest: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    value.get("scripts").and_then(|scripts| scripts.as_object()).map(|scripts| scripts.keys().cloned().collect()).unwrap_or_default()
}

fn node_manager(root: &Path) -> &'static str {
    let has = |name: &str| root.join(name).is_file();
    if has("pnpm-lock.yaml") {
        "pnpm"
    } else if has("yarn.lock") {
        "yarn"
    } else if has("bun.lockb") || has("bun.lock") {
        "bun"
    } else {
        "npm"
    }
}

/// Whether a makefile or `build.ninja` has a target named `target`.
fn has_target(file: &Path, target: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(file) else {
        return false;
    };
    text.lines().any(|line| {
        // make: `test:` or `test: deps`; ninja: `build test: phony …`.
        let line = line.trim_end();
        let line = line.strip_prefix("build ").unwrap_or(line);
        line.strip_prefix(target).is_some_and(|rest| rest.starts_with(':') && !rest.starts_with(":="))
    })
}

fn makefile(root: &Path) -> PathBuf {
    ["GNUmakefile", "makefile", "Makefile"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| root.join("Makefile"))
}

fn jobs() -> String {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).to_string()
}

/// The first of `names` found, or why none was.
fn find_program(names: &[&str]) -> Result<PathBuf, String> {
    names.iter().find_map(|name| dove_os::paths::find_program(name)).ok_or_else(|| format!("{} was not found on PATH", names[0]))
}

fn step(program: PathBuf, display_program: &str, args: &[&str], cwd: &Path, tool: Tool) -> Step {
    Step {
        program,
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: cwd.to_path_buf(),
        display: std::iter::once(display_program).chain(args.iter().copied()).collect::<Vec<_>>().join(" "),
        tool,
        env: Vec::new(),
    }
}

/// The arguments that have cargo draw its progress bar ("Building [===>  ]
/// 148/212: dove") into a pipe too: the only place it says how many crates
/// there are in all. A reader keeps the bar's last state (see
/// [`crate::read_lines`]).
pub const CARGO_PROGRESS: [&str; 4] = ["--config", "term.progress.when=\"always\"", "--config", "term.progress.width=100"];

fn cargo_progress(step: &mut Step) {
    step.args.extend(CARGO_PROGRESS.map(String::from));
}

/// A path relative to `root` for a command line, with `/` separators.
pub(crate) fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

impl Project {
    /// A short name for the build system ("Cargo", "CMake · ninja").
    pub fn label(&self) -> String {
        match &self.system {
            System::Cargo => "Cargo".into(),
            System::CMake { .. } => "CMake".into(),
            System::Ninja => "Ninja".into(),
            System::Make => "Make".into(),
            System::Go => "Go".into(),
            System::Node { manager, .. } => (*manager).into(),
        }
    }

    /// The commands for `job`, or why there are none (a missing tool, no
    /// test target).
    pub fn plan(&self, job: Job) -> Result<Plan, String> {
        self.plan_in(job, &Scope::default())
    }

    /// The commands for `job` in `scope`: its configuration (CMake's build
    /// folder and `--config`, cargo's `--release`) and, for a build, only
    /// its target (`--target`, `--bin`, the go package).
    pub fn plan_in(&self, job: Job, scope: &Scope) -> Result<Plan, String> {
        let root = &self.root;
        let mut steps = Vec::new();
        let config = scope.config.as_ref();
        let target = scope.target.as_ref().filter(|_| job != Job::Test);
        match &self.system {
            System::Cargo => {
                let cargo = find_program(&["cargo"])?;
                let verb = match job {
                    Job::Build => "build",
                    Job::Check => "check",
                    Job::Test => "test",
                };
                let mut args = vec![verb];
                if config.is_some_and(|config| config.name == "Release") {
                    args.push("--release");
                }
                if let Some(target_args) = target.and_then(Target::cargo_args) {
                    args.extend(target_args);
                }
                let mut step = step(cargo, "cargo", &args, root, Tool::Cargo);
                // The JSON gives the diagnostics; the colour is for the log.
                step.args.push("--message-format=json-diagnostic-rendered-ansi".into());
                step.args.push("--color=always".into());
                cargo_progress(&mut step);
                steps.push(step);
            }
            System::CMake { build_dir } => {
                let cmake = find_program(&["cmake"])?;
                let build_dir = match config.and_then(|config| config.build_dir.as_ref()).or(build_dir.as_ref()) {
                    Some(dir) => dir.clone(),
                    None => {
                        let dir = root.join("build");
                        let mut args = vec!["-S", ".", "-B", "build", "-DCMAKE_EXPORT_COMPILE_COMMANDS=ON"];
                        if dove_os::paths::find_program("ninja").is_some() {
                            args.extend(["-G", "Ninja", "-DCMAKE_BUILD_TYPE=Debug"]);
                        }
                        steps.push(step(cmake.clone(), "cmake", &args, root, Tool::CFamily));
                        dir
                    }
                };
                let dir = relative(root, &build_dir);
                let multi_config = multi_config(&build_dir);
                let config_name = config.filter(|config| config.multi_config).map_or("Debug", |config| config.name.as_str());
                let target = target.map(|target| target.name.as_str());
                steps.push(cmake_build(cmake, root, &build_dir, multi_config.then_some(config_name), target));
                if job == Job::Test {
                    let ctest = cmake_sibling("ctest").map_or_else(|| find_program(&["ctest"]), Ok)?;
                    let mut args = vec!["--test-dir", dir.as_str(), "--output-on-failure"];
                    if multi_config {
                        args.extend(["-C", config_name]);
                    }
                    steps.push(step(ctest, "ctest", &args, root, Tool::CFamily));
                }
            }
            System::Ninja => {
                let ninja = find_program(&["ninja"])?;
                let args: &[&str] = match job {
                    Job::Build | Job::Check => &[],
                    Job::Test if has_target(&root.join("build.ninja"), "test") => &["test"],
                    Job::Test => return Err("build.ninja has no test target".into()),
                };
                steps.push(step(ninja, "ninja", args, root, Tool::CFamily));
            }
            System::Make => {
                let make = find_program(&["make", "mingw32-make", "gmake"])?;
                let file = makefile(root);
                let jobs = format!("-j{}", jobs());
                let args: Vec<&str> = match job {
                    Job::Build | Job::Check => vec![jobs.as_str()],
                    Job::Test => match ["test", "check"].into_iter().find(|target| has_target(&file, target)) {
                        Some(target) => vec![target],
                        None => return Err("The makefile has no test or check target".into()),
                    },
                };
                steps.push(step(make, "make", &args, root, Tool::CFamily));
            }
            System::Go => {
                let go = find_program(&["go"])?;
                steps.push(match job {
                    Job::Build => {
                        let package = target.and_then(Target::go_package).unwrap_or("./...");
                        step(go, "go", &["build", package], root, Tool::Go)
                    }
                    Job::Check => step(go, "go", &["vet", "./..."], root, Tool::GoVet),
                    Job::Test => {
                        let mut step = step(go, "go", &["test", "./..."], root, Tool::GoTest);
                        step.args.insert(1, "-json".into());
                        step
                    }
                });
            }
            System::Node { manager, scripts } => {
                let program = find_program(&[*manager])?;
                let has = |name: &str| scripts.iter().any(|script| script == name);
                let script = match job {
                    Job::Build => has("build").then_some("build"),
                    Job::Check => ["typecheck", "check", "lint", "tsc"].into_iter().find(|name| has(name)),
                    Job::Test => has("test").then_some("test"),
                }
                .ok_or_else(|| match job {
                    Job::Build => "package.json has no build script".to_owned(),
                    Job::Check => "package.json has no typecheck, check or lint script".to_owned(),
                    Job::Test => "package.json has no test script".to_owned(),
                })?;
                steps.push(step(program, manager, &["run", script], root, Tool::Node));
            }
        }
        // Configuring comes before building and building before testing, so
        // the last step is the one the job is about.
        let command = steps.last().map(|step| step.display.clone()).unwrap_or_default();
        Ok(Plan { job, steps, command })
    }

    /// The project's tasks beyond Build, Check and Test that it really
    /// has, each as the plan that runs it: `cargo clippy` (when clippy is
    /// installed), `cargo bench` (when the project has benchmarks), and a
    /// package's scripts that are neither those jobs' nor a dev server's.
    pub fn more_tasks(&self) -> Vec<Plan> {
        let root = &self.root;
        let mut plans = Vec::new();
        match &self.system {
            System::Cargo => {
                let Ok(cargo) = find_program(&["cargo"]) else { return plans };
                let cargo_plan = |job: Job, args: &[&str]| {
                    let mut step = step(cargo.clone(), "cargo", args, root, Tool::Cargo);
                    let command = step.display.clone();
                    step.args.push("--message-format=json-diagnostic-rendered-ansi".into());
                    step.args.push("--color=always".into());
                    cargo_progress(&mut step);
                    Plan { job, steps: vec![step], command }
                };
                if dove_os::paths::find_program("cargo-clippy").is_some() {
                    plans.push(cargo_plan(Job::Check, &["clippy"]));
                }
                for bench in benchmarks(root) {
                    match &bench {
                        Some(name) => plans.push(cargo_plan(Job::Build, &["bench", "--bench", name])),
                        None => plans.push(cargo_plan(Job::Build, &["bench"])),
                    }
                }
            }
            System::Node { manager, scripts } => {
                let Ok(program) = find_program(&[*manager]) else { return plans };
                let check = ["typecheck", "check", "lint", "tsc"].into_iter().find(|name| scripts.iter().any(|script| script == name));
                // npm runs `prebuild`/`postbuild` around `build` itself.
                let hook = |script: &str| {
                    ["pre", "post"]
                        .into_iter()
                        .any(|prefix| script.strip_prefix(prefix).is_some_and(|rest| scripts.iter().any(|other| other == rest)))
                };
                for script in scripts {
                    let taken = script == "build" || script == "test" || Some(script.as_str()) == check;
                    if taken || is_dev_server(script) || hook(script) {
                        continue;
                    }
                    let step = step(program.clone(), manager, &["run", script], root, Tool::Node);
                    let command = step.display.clone();
                    plans.push(Plan { job: Job::Build, steps: vec![step], command });
                }
            }
            System::CMake { .. } | System::Ninja | System::Make | System::Go => {}
        }
        plans
    }
}

/// Whether the CMake build folder uses a multi-config generator (Visual
/// Studio, Xcode, Ninja Multi-Config), which needs `--config`.
fn multi_config(build_dir: &Path) -> bool {
    std::fs::read_to_string(build_dir.join("CMakeCache.txt")).is_ok_and(|cache| cmake_multi_config(&cache))
}

/// `name` next to the cmake that was found (ctest ships with it).
fn cmake_sibling(name: &str) -> Option<PathBuf> {
    let cmake = dove_os::paths::find_program("cmake")?;
    let file = dove_os::paths::exe(name);
    let sibling = cmake.parent()?.join(file);
    sibling.is_file().then_some(sibling)
}

/// `cmake --build <build_dir> -j <cores>` run in `root`, with `--config`
/// for a multi-config build folder and `--target` for one target: the
/// build the Run view's jobs and the Tests panel's CTest runs start with.
pub fn cmake_build(cmake: PathBuf, root: &Path, build_dir: &Path, config: Option<&str>, target: Option<&str>) -> Step {
    let dir = relative(root, build_dir);
    let jobs = jobs();
    let mut args = vec!["--build", dir.as_str(), "-j", jobs.as_str()];
    if let Some(config) = config {
        args.extend(["--config", config]);
    }
    if let Some(target) = target {
        args.extend(["--target", target]);
    }
    step(cmake, "cmake", &args, root, Tool::CFamily)
}

/// A package script that serves the app while it runs (the Run menu
/// starts those as background processes, not as tasks).
fn is_dev_server(script: &str) -> bool {
    let name = script.split(':').next().unwrap_or(script);
    matches!(name, "dev" | "start" | "serve" | "watch" | "preview")
}

/// A Cargo project's benchmarks, each `Some(name)` for `--bench name`:
/// the files of a `benches` folder at the root or in a member
/// (`crates/*/benches`), sorted. A `[[bench]]` declared elsewhere makes
/// one plain `None` (`cargo bench` runs them all).
fn benchmarks(root: &Path) -> Vec<Option<String>> {
    let mut dirs = vec![root.to_path_buf()];
    for parent in ["crates", "packages", "libs"] {
        if let Ok(entries) = std::fs::read_dir(root.join(parent)) {
            dirs.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
        }
    }
    let mut names = Vec::new();
    let mut declared = false;
    for dir in &dirs {
        if let Ok(entries) = std::fs::read_dir(dir.join("benches")) {
            names.extend(entries.filter_map(Result::ok).filter_map(|entry| {
                let path = entry.path();
                let file = path.extension().is_some_and(|ext| ext == "rs");
                let folder = path.join("main.rs").is_file();
                (file || folder).then(|| path.file_stem().map(|stem| stem.to_string_lossy().into_owned())).flatten()
            }));
        }
        declared |= std::fs::read_to_string(dir.join("Cargo.toml")).is_ok_and(|text| text.contains("[[bench]]"));
    }
    names.sort();
    names.dedup();
    if names.is_empty() {
        return if declared { vec![None] } else { Vec::new() };
    }
    names.into_iter().map(Some).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join("dove-build-detect").join(name);
        let _ = std::fs::remove_dir_all(&root);
        for (file, text) in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("temp dir");
            std::fs::write(path, text).expect("temp file");
        }
        root
    }

    #[test]
    fn detects_by_files() {
        let root = temp_project("cargo", &[("Cargo.toml", "[package]\nname = \"x\"\n")]);
        assert_eq!(detect(&root).map(|p| p.system), Some(System::Cargo));

        let root = temp_project(
            "cmake",
            &[("CMakeLists.txt", "project(k)\n"), ("build/debug/CMakeCache.txt", "CMAKE_GENERATOR:INTERNAL=Ninja\n")],
        );
        assert_eq!(detect(&root).map(|p| p.system), Some(System::CMake { build_dir: Some(root.join("build").join("debug")) }));

        let root = temp_project("go", &[("go.mod", "module example.com/k\n")]);
        assert_eq!(detect(&root).map(|p| p.system), Some(System::Go));

        let root = temp_project("node", &[("package.json", r#"{"scripts":{"build":"tsc","test":"vitest"}}"#), ("pnpm-lock.yaml", "")]);
        match detect(&root).map(|p| p.system) {
            Some(System::Node { manager, scripts }) => {
                assert_eq!(manager, "pnpm");
                assert!(scripts.contains(&"build".to_owned()));
            }
            other => panic!("expected a node project, got {other:?}"),
        }

        let root = temp_project("none", &[("README.md", "")]);
        assert_eq!(detect(&root), None);
    }

    #[test]
    fn make_and_ninja_targets() {
        let root = temp_project(
            "make",
            &[("Makefile", "CC := cc\nall: main\ncheck: all\n\t./run-tests\n"), ("build.ninja", "build test: phony run\n")],
        );
        assert!(!has_target(&root.join("Makefile"), "test"));
        assert!(has_target(&root.join("Makefile"), "check"));
        assert!(!has_target(&root.join("Makefile"), "CC"));
        assert!(has_target(&root.join("build.ninja"), "test"));
    }

    #[test]
    fn more_tasks_are_what_the_project_has() {
        let root = temp_project(
            "bench",
            &[
                ("Cargo.toml", "[workspace]\n"),
                ("crates/a/Cargo.toml", "[package]\nname = \"a\"\n"),
                ("crates/a/benches/tree.rs", ""),
                ("crates/a/benches/notes.md", ""),
            ],
        );
        assert_eq!(benchmarks(&root), [Some("tree".to_owned())]);
        let root =
            temp_project("declared-bench", &[("Cargo.toml", "[package]\nname = \"x\"\n\n[[bench]]\nname = \"b\"\npath = \"perf/b.rs\"\n")]);
        assert_eq!(benchmarks(&root), [None]);
        let root = temp_project("no-bench", &[("Cargo.toml", "[package]\nname = \"x\"\n")]);
        assert!(benchmarks(&root).is_empty());

        assert!(is_dev_server("dev"));
        assert!(is_dev_server("start:prod"));
        assert!(!is_dev_server("format"));
    }
}
