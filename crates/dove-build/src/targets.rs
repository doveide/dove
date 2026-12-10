//! What a project can run: the executables it builds, its build
//! configurations and the toolchain that builds them ([`RunOptions`]), for
//! the run configuration pill and Run.
//!
//! CMake projects are read through CMake's file API (the `codemodel-v2`
//! reply under `<build>/.cmake/api/v1`, asked for and configured once when
//! it is missing) and the compiler files CMake writes at configure time;
//! cargo projects through `cargo metadata` and `rustc -vV`; go modules
//! through `go list` and `go env`.

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Project, System,
    detect::{cmake_build_dirs, cmake_cache_value, cmake_multi_config, relative},
};

/// What a project can run, and how it is built.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// The project's name: CMake's `project()`, the root cargo package, the
    /// go module's last segment, else the folder's name.
    pub name: String,
    /// The executables it builds, the project's own first.
    pub targets: Vec<Target>,
    /// Its build configurations ("Debug", "Release"); none for go.
    pub configs: Vec<Config>,
    /// The compiler ("clang 19", "rustc 1.91", "go 1.23") and architecture
    /// ("x64") when no configuration says otherwise.
    pub compiler: Option<String>,
    pub arch: Option<String>,
}

/// A build configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// "Debug", "Release", "RelWithDebInfo".
    pub name: String,
    /// The CMake build folder it is built in.
    pub build_dir: Option<PathBuf>,
    /// That folder's generator holds several configurations (Visual Studio,
    /// Xcode, Ninja Multi-Config), so builds name it with `--config`.
    pub multi_config: bool,
    /// The folder's compiler and architecture, when they differ per folder.
    pub compiler: Option<String>,
    pub arch: Option<String>,
}

/// An executable the project builds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    kind: TargetKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TargetKind {
    /// A CMake executable: the file each configuration builds, by name.
    Artifacts(Vec<(String, PathBuf)>),
    /// A cargo `bin` target of `package`.
    Cargo { package: String, target_dir: PathBuf },
    /// A go main package, as `go build` takes it (`./cmd/kestrel`).
    Go { package: String },
}

/// The target and configuration picked in the run configuration menu, kept
/// per project. `None` means the default: the target named like the
/// project (else the first), and the first configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Selection {
    pub target: Option<String>,
    pub config: Option<String>,
}

/// What a build is limited to: the configuration to build, and the one
/// target (for Run). Empty, the build system's defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub config: Option<Config>,
    pub target: Option<Target>,
}

/// A program to start, as a shell would be told to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

impl RunOptions {
    /// The selected configuration, else the first.
    pub fn config(&self, selection: &Selection) -> Option<&Config> {
        selection.config.as_ref().and_then(|name| self.configs.iter().find(|config| &config.name == name)).or_else(|| self.configs.first())
    }

    /// The selected target, else the one named like the project, else the
    /// first.
    pub fn target(&self, selection: &Selection) -> Option<&Target> {
        selection
            .target
            .as_ref()
            .and_then(|name| self.targets.iter().find(|target| &target.name == name))
            .or_else(|| self.targets.iter().find(|target| target.name == self.name))
            .or_else(|| self.targets.first())
    }

    /// The compiler and architecture of the selected configuration.
    pub fn toolchain(&self, selection: &Selection) -> (Option<&str>, Option<&str>) {
        let config = self.config(selection);
        (
            config.and_then(|config| config.compiler.as_deref()).or(self.compiler.as_deref()),
            config.and_then(|config| config.arch.as_deref()).or(self.arch.as_deref()),
        )
    }

    /// What to build for `selection`: its configuration, and its target when
    /// `with_target` (Run builds only what it runs).
    pub fn scope(&self, selection: &Selection, with_target: bool) -> Scope {
        Scope { config: self.config(selection).cloned(), target: if with_target { self.target(selection).cloned() } else { None } }
    }

    /// How to start the selected target of `project` once it is built.
    pub fn run_command(&self, project: &Project, selection: &Selection) -> Result<RunCommand, String> {
        let target = self.target(selection).ok_or_else(|| format!("{} builds no executable to run", self.name))?;
        let config = self.config(selection);
        let program = match &target.kind {
            TargetKind::Artifacts(artifacts) => config
                .and_then(|config| artifacts.iter().find(|(name, _)| *name == config.name))
                .or_else(|| artifacts.first())
                .map(|(_, path)| path.clone())
                .ok_or_else(|| format!("CMake reported no file for {}", target.name))?,
            TargetKind::Cargo { target_dir, .. } => {
                let profile = match config.map(|config| config.name.as_str()) {
                    Some("Release") => "release",
                    _ => "debug",
                };
                target_dir.join(profile).join(format!("{}{}", target.name, std::env::consts::EXE_SUFFIX))
            }
            TargetKind::Go { package } => {
                return Ok(RunCommand {
                    program: PathBuf::from("go"),
                    args: vec!["run".into(), package.clone()],
                    cwd: project.root.clone(),
                });
            }
        };
        Ok(RunCommand { program, args: Vec::new(), cwd: project.root.clone() })
    }
}

impl Target {
    /// The arguments that limit a cargo build to this target.
    pub(crate) fn cargo_args(&self) -> Option<[&str; 4]> {
        match &self.kind {
            TargetKind::Cargo { package, .. } => Some(["-p", package.as_str(), "--bin", self.name.as_str()]),
            _ => None,
        }
    }

    /// The package a go build of this target names (`./cmd/kestrel`); `None`
    /// for targets that aren't go packages.
    pub fn go_package(&self) -> Option<&str> {
        match &self.kind {
            TargetKind::Go { package } => Some(package.as_str()),
            _ => None,
        }
    }
}

impl Project {
    /// What the project can run (runs the build system's tools; call it off
    /// the UI thread). Build systems without executable targets (make,
    /// ninja, npm) give just the name.
    pub fn run_options(&self) -> RunOptions {
        let mut options = match &self.system {
            System::CMake { .. } => cmake_options(&self.root),
            System::Cargo => cargo_options(&self.root),
            System::Go => go_options(&self.root),
            System::Ninja | System::Make | System::Node { .. } => RunOptions::default(),
        };
        if options.name.is_empty() {
            options.name = folder_name(&self.root);
        }
        options
    }
}

fn folder_name(root: &Path) -> String {
    root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| root.to_string_lossy().into_owned())
}

/// How long a build-system probe (`cmake`, `cargo metadata`, `go list`) may
/// run before dove kills it so a stalled configure never leaves child
/// processes behind.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// The output of a tool, when it ran and succeeded within [`PROBE_TIMEOUT`].
fn output(program: &Path, args: &[&str], cwd: &Path) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    dove_os::spawn::quiet(&mut command);
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // Drain stdout on a helper thread so a verbose tool never blocks on a full
    // pipe while we poll `try_wait` with a deadline.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    status.filter(|status| status.success()).map(|_| String::from_utf8_lossy(&bytes).into_owned())
}

/// "x64", "arm64" or "x86" for the ways compilers and systems spell them.
fn arch_label(arch: &str) -> Option<String> {
    let arch = arch.trim();
    if arch.is_empty() {
        return None;
    }
    Some(
        match arch.to_ascii_lowercase().as_str() {
            "x64" | "amd64" | "x86_64" | "x86-64" => "x64",
            "arm64" | "aarch64" | "arm64ec" => "arm64",
            "x86" | "i386" | "i486" | "i586" | "i686" | "386" | "win32" => "x86",
            "arm" | "armv7" | "armv7l" => "arm",
            other => return Some(other.to_owned()),
        }
        .to_owned(),
    )
}

/// "clang 19" from CMake's compiler id and version.
fn cmake_compiler_label(id: &str, version: &str) -> Option<String> {
    let name = match id {
        "" => return None,
        "Clang" | "AppleClang" | "ARMClang" => "clang".to_owned(),
        "GNU" => "gcc".to_owned(),
        "MSVC" => "msvc".to_owned(),
        "IntelLLVM" => "icx".to_owned(),
        other => other.to_ascii_lowercase(),
    };
    Some(match version.split('.').next().filter(|major| !major.is_empty()) {
        Some(major) => format!("{name} {major}"),
        None => name,
    })
}

/// The value of `set(<name> "<value>")` in a CMake script.
fn cmake_set<'a>(script: &'a str, name: &str) -> Option<&'a str> {
    script.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("set(")?.strip_prefix(name)?;
        let value = rest.trim_start().strip_prefix('"')?;
        value.split('"').next()
    })
}

/// The compiler and architecture CMake found when it configured `dir`:
/// `CMakeFiles/<version>/CMakeCXXCompiler.cmake` (or the C one) and
/// `CMakeSystem.cmake`.
fn cmake_toolchain(dir: &Path) -> (Option<String>, Option<String>) {
    let Ok(entries) = std::fs::read_dir(dir.join("CMakeFiles")) else {
        return (None, None);
    };
    let Some(version_dir) = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with(|c: char| c.is_ascii_digit()))
        })
        .max()
    else {
        return (None, None);
    };
    let mut compiler = None;
    let mut arch = None;
    for (file, lang) in [("CMakeCXXCompiler.cmake", "CXX"), ("CMakeCCompiler.cmake", "C")] {
        let Ok(script) = std::fs::read_to_string(version_dir.join(file)) else {
            continue;
        };
        let id = cmake_set(&script, &format!("CMAKE_{lang}_COMPILER_ID")).unwrap_or("");
        let version = cmake_set(&script, &format!("CMAKE_{lang}_COMPILER_VERSION")).unwrap_or("");
        compiler = cmake_compiler_label(id, version);
        arch = cmake_set(&script, &format!("CMAKE_{lang}_COMPILER_ARCHITECTURE_ID")).and_then(arch_label);
        if compiler.is_some() {
            break;
        }
    }
    if arch.is_none()
        && let Ok(script) = std::fs::read_to_string(version_dir.join("CMakeSystem.cmake"))
    {
        arch = cmake_set(&script, "CMAKE_SYSTEM_PROCESSOR").and_then(arch_label);
    }
    (compiler, arch)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The newest `index-*.json` of a file API reply folder.
fn latest_index(reply: &Path) -> Option<PathBuf> {
    std::fs::read_dir(reply)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("index-") && name.ends_with(".json"))
        })
        .max()
}

/// Whether `path` is the runnable file among an executable's artifacts
/// (not its `.pdb`, `.ilk` or import library).
fn is_executable_artifact(path: &str) -> bool {
    match std::env::consts::EXE_SUFFIX {
        "" => !path.ends_with(".pdb") && !path.ends_with(".dSYM"),
        suffix => path.to_ascii_lowercase().ends_with(suffix),
    }
}

/// The executables of the CMake build folder `dir`, by configuration:
/// `(configuration, [(target, file)])`. Asks the file API for the code
/// model first, configuring once when there is no reply yet.
fn cmake_codemodel(dir: &Path) -> Vec<(String, Vec<(String, PathBuf)>)> {
    let api = dir.join(".cmake").join("api").join("v1");
    let query = api.join("query").join("codemodel-v2");
    if !query.is_file() {
        let _ = std::fs::create_dir_all(api.join("query"));
        let _ = std::fs::write(&query, "");
    }
    let reply = api.join("reply");
    let index = latest_index(&reply).or_else(|| {
        // The reply is written at configure time.
        let cmake = dove_os::paths::find_program("cmake")?;
        let dir_arg = dir.to_string_lossy().into_owned();
        output(&cmake, &[dir_arg.as_str()], dir)?;
        latest_index(&reply)
    });
    let Some(index) = index.and_then(|index| read_json(&index)) else {
        return Vec::new();
    };
    let Some(model) = index.pointer("/reply/codemodel-v2/jsonFile").and_then(Value::as_str).and_then(|file| read_json(&reply.join(file)))
    else {
        return Vec::new();
    };
    let top = model.pointer("/paths/build").and_then(Value::as_str).map(PathBuf::from).unwrap_or_else(|| dir.to_path_buf());
    let configurations = model.get("configurations").and_then(Value::as_array);
    configurations
        .into_iter()
        .flatten()
        .map(|configuration| {
            let name = configuration.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
            let targets = configuration
                .get("targets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|target| {
                    let file = target.get("jsonFile").and_then(Value::as_str)?;
                    let target = read_json(&reply.join(file))?;
                    if target.get("type").and_then(Value::as_str) != Some("EXECUTABLE") {
                        return None;
                    }
                    let name = target.get("name").and_then(Value::as_str)?.to_owned();
                    let artifact = target
                        .get("artifacts")
                        .and_then(Value::as_array)?
                        .iter()
                        .filter_map(|artifact| artifact.get("path").and_then(Value::as_str))
                        .find(|path| is_executable_artifact(path))?;
                    // Relative to the top of the build tree, or absolute.
                    Some((name, top.join(artifact)))
                })
                .collect();
            (name, targets)
        })
        .collect()
}

fn cmake_options(root: &Path) -> RunOptions {
    let mut options = RunOptions::default();
    for dir in cmake_build_dirs(root) {
        let Ok(cache) = std::fs::read_to_string(dir.join("CMakeCache.txt")) else {
            continue;
        };
        if options.name.is_empty()
            && let Some(name) = cmake_cache_value(&cache, "CMAKE_PROJECT_NAME").filter(|name| !name.is_empty())
        {
            options.name = name.to_owned();
        }
        let multi_config = cmake_multi_config(&cache);
        let model = cmake_codemodel(&dir);
        // A single-config folder builds its CMAKE_BUILD_TYPE (named after
        // the folder when that is empty); a multi-config one each type.
        let names: Vec<String> = if multi_config {
            let listed: Vec<String> = model.iter().map(|(name, _)| name.clone()).filter(|name| !name.is_empty()).collect();
            if !listed.is_empty() {
                listed
            } else {
                cmake_cache_value(&cache, "CMAKE_CONFIGURATION_TYPES")
                    .filter(|types| !types.is_empty())
                    .unwrap_or("Debug;Release;RelWithDebInfo;MinSizeRel")
                    .split(';')
                    .map(str::to_owned)
                    .collect()
            }
        } else {
            vec![
                cmake_cache_value(&cache, "CMAKE_BUILD_TYPE")
                    .filter(|build_type| !build_type.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| folder_name(&dir)),
            ]
        };
        // Two folders of the same type: the first (by `cmake_build_dirs`'
        // order) is the one built.
        if names.iter().all(|name| options.configs.iter().any(|config| &config.name == name)) {
            continue;
        }
        let (compiler, arch) = cmake_toolchain(&dir);
        if options.compiler.is_none() {
            options.compiler.clone_from(&compiler);
            options.arch.clone_from(&arch);
        }
        for name in &names {
            if !options.configs.iter().any(|config| &config.name == name) {
                options.configs.push(Config {
                    name: name.clone(),
                    build_dir: Some(dir.clone()),
                    multi_config,
                    compiler: compiler.clone(),
                    arch: arch.clone(),
                });
            }
        }
        for (configuration, targets) in model {
            let config = if multi_config { configuration } else { names[0].clone() };
            for (name, path) in targets {
                match options.targets.iter_mut().find(|target| target.name == name) {
                    Some(Target { kind: TargetKind::Artifacts(artifacts), .. }) => artifacts.push((config.clone(), path)),
                    Some(_) => {}
                    None => options.targets.push(Target { name, kind: TargetKind::Artifacts(vec![(config.clone(), path)]) }),
                }
            }
        }
    }
    options
}

/// "rustc 1.91" and the host's architecture, from `rustc -vV`.
fn rustc_toolchain(root: &Path) -> (Option<String>, Option<String>) {
    let Some(text) = dove_os::paths::find_program("rustc").and_then(|rustc| output(&rustc, &["-vV"], root)) else {
        return (None, None);
    };
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)).map(str::trim);
    let compiler = field("release:").map(|release| {
        let mut parts = release.split(['.', '-']);
        match (parts.next(), parts.next()) {
            (Some(major), Some(minor)) => format!("rustc {major}.{minor}"),
            _ => format!("rustc {release}"),
        }
    });
    let arch = field("host:").and_then(|host| host.split('-').next()).and_then(arch_label);
    (compiler, arch)
}

fn cargo_options(root: &Path) -> RunOptions {
    let mut options = RunOptions::default();
    let metadata = dove_os::paths::find_program("cargo")
        .and_then(|cargo| output(&cargo, &["metadata", "--no-deps", "--format-version", "1"], root))
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if let Some(metadata) = metadata {
        let target_dir = metadata.get("target_directory").and_then(Value::as_str).map(PathBuf::from).unwrap_or_else(|| root.join("target"));
        let mut packages: Vec<&Value> = metadata.get("packages").and_then(Value::as_array).into_iter().flatten().collect();
        let root_dir = crate::paths::canonical(root);
        let is_root = |package: &Value| {
            package
                .get("manifest_path")
                .and_then(Value::as_str)
                .and_then(|manifest| Path::new(manifest).parent().map(crate::paths::canonical))
                .is_some_and(|dir| dir == root_dir)
        };
        // The root package first; the rest as cargo lists them.
        packages.sort_by_key(|package| !is_root(package));
        if let Some(package) = packages.first().filter(|package| is_root(package)) {
            options.name = package.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
        }
        for package in packages {
            let Some(package_name) = package.get("name").and_then(Value::as_str) else {
                continue;
            };
            for target in package.get("targets").and_then(Value::as_array).into_iter().flatten() {
                let is_bin =
                    target.get("kind").and_then(Value::as_array).is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bin")));
                let Some(name) = target.get("name").and_then(Value::as_str).filter(|_| is_bin) else {
                    continue;
                };
                if options.targets.iter().any(|target| target.name == name) {
                    continue;
                }
                options.targets.push(Target {
                    name: name.to_owned(),
                    kind: TargetKind::Cargo { package: package_name.to_owned(), target_dir: target_dir.clone() },
                });
            }
        }
    }
    let (compiler, arch) = rustc_toolchain(root);
    options.compiler = compiler;
    options.arch = arch;
    options.configs = ["Debug", "Release"]
        .into_iter()
        .map(|name| Config { name: name.to_owned(), build_dir: None, multi_config: false, compiler: None, arch: None })
        .collect();
    options
}

fn go_options(root: &Path) -> RunOptions {
    let mut options = RunOptions::default();
    if let Ok(module) = std::fs::read_to_string(root.join("go.mod"))
        && let Some(path) = module.lines().find_map(|line| line.trim().strip_prefix("module "))
    {
        let path = path.trim().trim_matches('"');
        options.name = path.rsplit('/').next().unwrap_or(path).to_owned();
    }
    let Some(go) = dove_os::paths::find_program("go") else {
        return options;
    };
    if let Some(dirs) = output(&go, &["list", "-f", r#"{{if eq .Name "main"}}{{.Dir}}{{end}}"#, "./..."], root) {
        // go prints package dirs with symlinks resolved, so compare against
        // the root resolved the same way.
        let root_dir = crate::paths::canonical(root);
        for dir in dirs.lines().map(str::trim).filter(|dir| !dir.is_empty()) {
            let dir = Path::new(dir);
            let rel = relative(&root_dir, &crate::paths::canonical(dir));
            let (name, package) =
                if rel.is_empty() || rel == "." { (options.name.clone(), ".".to_owned()) } else { (folder_name(dir), format!("./{rel}")) };
            if name.is_empty() || options.targets.iter().any(|target| target.name == name) {
                continue;
            }
            options.targets.push(Target { name, kind: TargetKind::Go { package } });
        }
    }
    if let Some(env) = output(&go, &["env", "GOVERSION", "GOARCH"], root) {
        let mut lines = env.lines().map(str::trim);
        options.compiler = lines.next().and_then(|version| {
            let version = version.strip_prefix("go")?;
            let mut parts = version.split('.');
            Some(match (parts.next(), parts.next()) {
                (Some(major), Some(minor)) => format!("go {major}.{minor}"),
                _ => format!("go {version}"),
            })
        });
        options.arch = lines.next().and_then(arch_label);
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(cmake_compiler_label("Clang", "19.1.0").as_deref(), Some("clang 19"));
        assert_eq!(cmake_compiler_label("GNU", "14.2.0").as_deref(), Some("gcc 14"));
        assert_eq!(cmake_compiler_label("MSVC", "19.40.33811.0").as_deref(), Some("msvc 19"));
        assert_eq!(cmake_compiler_label("", ""), None);
        assert_eq!(arch_label("AMD64").as_deref(), Some("x64"));
        assert_eq!(arch_label("aarch64").as_deref(), Some("arm64"));
        assert_eq!(arch_label(""), None);
        let script = "set(CMAKE_CXX_COMPILER_ID \"Clang\")\nset(CMAKE_CXX_COMPILER_VERSION \"19.1.0\")\n";
        assert_eq!(cmake_set(script, "CMAKE_CXX_COMPILER_ID"), Some("Clang"));
        assert_eq!(cmake_set(script, "CMAKE_CXX_COMPILER"), None);
    }

    #[test]
    fn reads_a_cmake_reply() {
        let root = std::env::temp_dir().join("dove-build-targets").join("cmake");
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("build").join("debug");
        let reply = dir.join(".cmake/api/v1/reply");
        std::fs::create_dir_all(&reply).expect("temp dir");
        std::fs::create_dir_all(dir.join("CMakeFiles/3.30.2")).expect("temp dir");
        std::fs::write(root.join("CMakeLists.txt"), "project(kestrel)\n").expect("temp file");
        std::fs::write(
            dir.join("CMakeCache.txt"),
            "CMAKE_BUILD_TYPE:STRING=Debug\nCMAKE_PROJECT_NAME:STATIC=kestrel\nCMAKE_GENERATOR:INTERNAL=Ninja\n",
        )
        .expect("temp file");
        std::fs::write(
            dir.join("CMakeFiles/3.30.2/CMakeCXXCompiler.cmake"),
            "set(CMAKE_CXX_COMPILER_ID \"Clang\")\nset(CMAKE_CXX_COMPILER_VERSION \"19.1.0\")\nset(CMAKE_CXX_COMPILER_ARCHITECTURE_ID \"x64\")\n",
        )
        .expect("temp file");
        std::fs::write(reply.join("index-2026.json"), r#"{"reply":{"codemodel-v2":{"jsonFile":"codemodel.json"}}}"#).expect("temp file");
        let top = dir.to_string_lossy().replace('\\', "/");
        std::fs::write(
            reply.join("codemodel.json"),
            format!(
                r#"{{"paths":{{"build":"{top}"}},"configurations":[{{"name":"Debug","targets":[{{"name":"kestrel","jsonFile":"t1.json"}},{{"name":"core","jsonFile":"t2.json"}}]}}]}}"#
            ),
        )
        .expect("temp file");
        let exe = format!("bin/{}", dove_os::paths::exe("kestrel"));
        std::fs::write(reply.join("t1.json"), format!(r#"{{"name":"kestrel","type":"EXECUTABLE","artifacts":[{{"path":"{exe}"}}]}}"#))
            .expect("temp file");
        std::fs::write(reply.join("t2.json"), r#"{"name":"core","type":"STATIC_LIBRARY","artifacts":[{"path":"core.lib"}]}"#)
            .expect("temp file");

        let options = cmake_options(&root);
        assert_eq!(options.name, "kestrel");
        assert_eq!(options.targets.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["kestrel"]);
        assert_eq!(options.configs.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Debug"]);
        let selection = Selection::default();
        assert_eq!(options.toolchain(&selection), (Some("clang 19"), Some("x64")));
        let project = Project { root: root.clone(), system: System::CMake { build_dir: Some(dir.clone()) } };
        let run = options.run_command(&project, &selection).expect("a run command");
        assert_eq!(run.program, PathBuf::from(&top).join(exe));
        assert_eq!(run.cwd, root);
    }

    #[cfg(unix)]
    #[test]
    fn names_go_packages_of_a_project_behind_a_symlink() {
        if dove_os::paths::find_program("go").is_none() {
            return;
        }
        let base = std::env::temp_dir().join("dove-build-targets").join("go-symlink");
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("real");
        let api = real.join("cmd").join("api");
        std::fs::create_dir_all(&api).expect("temp dir");
        std::fs::write(real.join("go.mod"), "module example.com/shop\n\ngo 1.21\n").expect("temp file");
        std::fs::write(api.join("main.go"), "package main\n\nfunc main() {}\n").expect("temp file");
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let options = go_options(&link);
        let packages: Vec<_> = options.targets.iter().map(|target| (target.name.as_str(), target.go_package())).collect();
        assert_eq!(packages, [("api", Some("./cmd/api"))]);
    }
}
