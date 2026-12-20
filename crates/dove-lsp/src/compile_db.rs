//! A compilation database for a C/C++ project that has none, so that
//! clangd's background index reads the whole project: without one it knows
//! only the open files, and References on a method declared in a header
//! finds the declaration alone. A project clangd finds a setup for by
//! itself (a `compile_commands.json` or `compile_flags.txt` above a source,
//! a `.clangd` naming a `CompilationDatabase`) gets none: dove's would
//! replace it.
//!
//! On Windows a Visual Studio project (`.vcxproj`, hand-made or written by
//! CMake's Visual Studio generator, which makes no `compile_commands.json`)
//! gives its files and their include folders, defines and language
//! standard, as `clang-cl` flags for MSVC's target, with the newest MSVC
//! toolset installed. The project's other sources get the flags of the
//! Visual Studio project that compiles the most files, else `clang` /
//! `clang++` with the usual include folders (the project's own, `include`,
//! `src`) and the standard its `CMakeLists.txt` asks for. Elsewhere a
//! Visual Studio project describes a build for another OS and is left out.
//!
//! The database goes under dove's own folder ([`dir_for`]), never into the
//! project; clangd keeps its index next to it.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

use serde_json::json;
use sha2::{Digest, Sha256};

/// The files a database lists (headers come from the files including them).
const SOURCE_EXTENSIONS: &[&str] = &["c", "cc", "cpp", "cxx", "c++", "m", "mm"];
/// Folders of other people's code or of generated files, at any depth.
const SKIPPED: &[&str] = &[
    "node_modules",
    "CMakeFiles",
    "third_party",
    "3rdparty",
    "vendor",
    "external",
    "extern",
    "deps",
    "vcpkg_installed",
    "packages",
    "Intermediate",
    "Saved",
    "__pycache__",
];
/// Build folders at the project's top: no sources, but maybe the Visual
/// Studio projects of a CMake build.
const BUILD_DIRS: &[&str] = &["build", "out", "target"];
/// Bounds on the walk, for a folder that is a whole drive rather than a project.
const MAX_SOURCES: usize = 50_000;
const MAX_ENTRIES: usize = 500_000;
/// How deep under a build folder Visual Studio projects are looked for
/// (`out/build/<preset>/<project>.vcxproj`).
const BUILD_DEPTH: usize = 3;
/// The `AdditionalOptions` that mean the same to `clang-cl`: the rest
/// (warnings, code generation) don't change what a file says.
const KEPT_OPTIONS: &[&str] =
    &["/D", "/U", "/I", "/FI", "/std:", "/Zc:", "/permissive", "/utf-8", "/source-charset:", "/external:I", "/EH", "/GR"];

/// How one source compiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub file: PathBuf,
    /// The compiler and its flags, the file last.
    pub arguments: Vec<String>,
}

/// The folder holding the database dove made for the project at `root`
/// (made or brought up to date now), or `None` when the project has no
/// C/C++ sources, clangd finds the project's own setup by itself, or it
/// couldn't be written. A drive or the home folder (a file opened outside
/// any project) is no project: nothing is made.
pub fn synthesize(root: &Path) -> Option<PathBuf> {
    let home = dove_home::home_dir();
    if root.parent().is_none() || home.is_some_and(|home| dove_os::paths::same_path(&home, root)) {
        return None;
    }
    let mut walk = Walk::default();
    walk.visit(root, true);
    if clangd_finds_setup(&walk.sources) {
        return None;
    }
    let visual_studio = cfg!(windows);
    let msvc = if visual_studio { msvc_tools() } else { None };
    let commands = commands_of(walk, root, visual_studio, msvc.as_deref());
    if commands.is_empty() {
        return None;
    }
    let dir = dir_for(root)?;
    match write(&dir, root, &commands) {
        Ok(()) => Some(dir),
        Err(err) => {
            log::warn!("could not write a compilation database for {}: {err}", root.display());
            None
        }
    }
}

/// Where dove keeps `root`'s database: `dove/clangd/<folder name>-<hash>`
/// in the machine-local data folder.
pub fn dir_for(root: &Path) -> Option<PathBuf> {
    let key = dove_os::paths::path_key(root);
    let hash = Sha256::digest(key.to_string_lossy().as_bytes());
    let hash: String = hash[..6].iter().map(|byte| format!("{byte:02x}")).collect();
    let name: String = root
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    Some(dove_home::data_local_dir()?.join("dove").join("clangd").join(format!("{name}-{hash}")))
}

/// `dir/compile_commands.json` for `commands`, left alone when it already
/// says that.
pub fn write(dir: &Path, root: &Path, commands: &[Command]) -> io::Result<()> {
    let directory = root.to_string_lossy();
    let entries: Vec<_> = commands
        .iter()
        .map(|command| json!({ "directory": directory, "file": command.file.to_string_lossy(), "arguments": command.arguments }))
        .collect();
    let text = serde_json::to_string_pretty(&entries)?;
    let path = dir.join("compile_commands.json");
    if std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    std::fs::write(path, text)
}

/// Whether clangd finds a setup for one of `sources` by itself, as it
/// looks in each folder above a file: `compile_commands.json` there or in
/// its `build` folder, `compile_flags.txt`, or a `.clangd` naming a
/// `CompilationDatabase`. A database dove passes would override those.
fn clangd_finds_setup(sources: &[PathBuf]) -> bool {
    let mut seen = HashSet::new();
    sources.iter().any(|source| {
        source.ancestors().skip(1).take_while(|dir| seen.insert(dir.to_path_buf())).any(|dir| {
            dir.join("compile_commands.json").is_file()
                || dir.join("build").join("compile_commands.json").is_file()
                || dir.join("compile_flags.txt").is_file()
                || std::fs::read_to_string(dir.join(".clangd")).is_ok_and(|text| text.contains("CompilationDatabase"))
        })
    })
}

/// A command for every C/C++ source of the project at `root`; with
/// `visual_studio` the flags its Visual Studio projects give, `msvc` being
/// the MSVC toolset they compile with.
pub fn commands(root: &Path, visual_studio: bool, msvc: Option<&Path>) -> Vec<Command> {
    let mut walk = Walk::default();
    walk.visit(root, true);
    commands_of(walk, root, visual_studio, msvc)
}

/// [`commands`] for the sources and projects `walk` found.
fn commands_of(walk: Walk, root: &Path, visual_studio: bool, msvc: Option<&Path>) -> Vec<Command> {
    let mut projects: Vec<Project> =
        if visual_studio { walk.projects.iter().filter_map(|path| Project::read(path, root, msvc)).collect() } else { Vec::new() };
    // The project compiling the most files gives the flags of the rest.
    projects.sort_by_key(|project| std::cmp::Reverse(project.files.len()));
    let mut listed = HashSet::new();
    let mut commands = Vec::new();
    let mut fallback = None;
    for project in &projects {
        let mut resolved = false;
        for file in &project.files {
            if file.is_file() {
                resolved = true;
                if listed.insert(dove_os::paths::path_key(file)) {
                    commands.push(command(&project.flags, file));
                }
            }
        }
        // A project none of whose files is there describes another build.
        if resolved && fallback.is_none() {
            fallback = Some(project.flags.clone());
        }
    }
    let (c, cpp) = match fallback {
        Some(flags) => (flags.clone(), flags),
        None => fallback_flags(root),
    };
    for file in walk.sources {
        if listed.insert(dove_os::paths::path_key(&file)) {
            let flags = if file.extension().is_some_and(|ext| ext == "c") { &c } else { &cpp };
            commands.push(command(flags, &file));
        }
    }
    commands
}

fn command(flags: &[String], file: &Path) -> Command {
    let mut arguments = flags.to_vec();
    arguments.push(file.to_string_lossy().into_owned());
    Command { file: file.to_path_buf(), arguments }
}

/// The sources and Visual Studio projects found under the project folder.
#[derive(Default)]
struct Walk {
    sources: Vec<PathBuf>,
    projects: Vec<PathBuf>,
    entries: usize,
}

impl Walk {
    /// Look through `dir`: the project's own folders for sources and Visual
    /// Studio projects, build folders (`top`'s) for projects only.
    fn visit(&mut self, dir: &Path, top: bool) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut dirs = Vec::new();
        for entry in entries.flatten() {
            self.entries += 1;
            if self.entries > MAX_ENTRIES || self.sources.len() >= MAX_SOURCES {
                return;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if SKIPPED.contains(&name.as_ref()) {
                    continue;
                }
                if (top && BUILD_DIRS.contains(&name.as_ref()))
                    || name.starts_with("cmake-build-")
                    || path.join("CMakeCache.txt").is_file()
                    || path.join(".ninja_log").is_file()
                {
                    self.visit_build(&path, BUILD_DEPTH);
                } else {
                    dirs.push(path);
                }
            } else if let Some(ext) = path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase()) {
                if SOURCE_EXTENSIONS.contains(&ext.as_str()) {
                    self.sources.push(path);
                } else if ext == "vcxproj" {
                    self.projects.push(path);
                }
            }
        }
        dirs.sort();
        for dir in dirs {
            self.visit(&dir, false);
        }
    }

    /// Look for Visual Studio projects in a build folder, `depth` deep.
    fn visit_build(&mut self, dir: &Path, depth: usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                return;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if depth > 1 && !name.starts_with('.') && !SKIPPED.contains(&name.as_ref()) {
                    self.visit_build(&path, depth - 1);
                }
            } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vcxproj")) {
                self.projects.push(path);
            }
        }
    }
}

/// The C and C++ flags for a project without a Visual Studio project:
/// its folder, `include` and `src` as include folders, and the standards
/// its `CMakeLists.txt` sets.
fn fallback_flags(root: &Path) -> (Vec<String>, Vec<String>) {
    let mut includes = vec![format!("-I{}", root.display())];
    for name in ["include", "src"] {
        let dir = root.join(name);
        if dir.is_dir() {
            includes.push(format!("-I{}", dir.display()));
        }
    }
    let cmake = std::fs::read_to_string(root.join("CMakeLists.txt")).unwrap_or_default();
    let mut c = vec!["clang".to_owned()];
    let mut cpp = vec!["clang++".to_owned()];
    if let Some(standard) = cmake_standard(&cmake, "C") {
        c.push(format!("-std=c{standard}"));
    }
    if let Some(standard) = cmake_standard(&cmake, "CXX") {
        cpp.push(format!("-std=c++{standard}"));
    }
    c.extend(includes.iter().cloned());
    cpp.extend(includes);
    (c, cpp)
}

/// The standard a `CMakeLists.txt` sets for `language` (`C`, `CXX`):
/// `set(CMAKE_CXX_STANDARD 20)` or `target_compile_features(… cxx_std_20)`.
fn cmake_standard(cmake: &str, language: &str) -> Option<String> {
    let number = |rest: &str| -> Option<String> {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        (!digits.is_empty()).then_some(digits)
    };
    let variable = format!("CMAKE_{language}_STANDARD");
    let feature = format!("{}_std_", language.to_ascii_lowercase());
    cmake.lines().find_map(|line| {
        let line = line.split('#').next().unwrap_or_default();
        if let Some(at) = line.find(&variable) {
            return number(line[at + variable.len()..].trim_start());
        }
        line.find(&feature).and_then(|at| number(&line[at + feature.len()..]))
    })
}

/// What a Visual Studio project says about its C/C++ files.
struct Project {
    files: Vec<PathBuf>,
    /// `clang-cl` and the flags, without the file.
    flags: Vec<String>,
}

impl Project {
    /// The project at `path`, its `clang-cl` flags with `msvc` as the MSVC
    /// toolset.
    fn read(path: &Path, root: &Path, msvc: Option<&Path>) -> Option<Project> {
        let text = std::fs::read_to_string(path).ok()?;
        let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).ok()?;
        let dir = path.parent()?;
        let solution = solution_dir(dir, root);
        let expand = |value: &str| -> Option<PathBuf> {
            let value = value.trim();
            if value.is_empty() || value.contains("%(") {
                return None;
            }
            let mut value = value.to_owned();
            // MSBuild's folder macros; all but MSBuildProjectDirectory end with a separator.
            for (name, folder, trailing) in [
                ("$(ProjectDir)", dir, true),
                ("$(MSBuildProjectDirectory)", dir, false),
                ("$(MSBuildThisFileDirectory)", dir, true),
                ("$(SolutionDir)", solution, true),
            ] {
                let mut folder = folder.to_string_lossy().into_owned();
                if trailing && !folder.ends_with(['\\', '/']) {
                    folder.push(std::path::MAIN_SEPARATOR);
                }
                value = value.replace(name, &folder);
            }
            if value.contains("$(") || value.contains('*') {
                return None;
            }
            Some(dir.join(value))
        };
        let files: Vec<PathBuf> = doc
            .descendants()
            .filter(|node| node.has_tag_name("ClCompile") && node.parent().is_some_and(|parent| parent.has_tag_name("ItemGroup")))
            .filter_map(|node| expand(node.attribute("Include")?))
            .collect();
        if files.is_empty() {
            return None;
        }
        // The settings of the Debug build (x64 first), else the first build's.
        let groups: Vec<_> = doc.descendants().filter(|node| node.has_tag_name("ItemDefinitionGroup")).collect();
        let condition = |node: &roxmltree::Node, part: &str| node.attribute("Condition").is_some_and(|condition| condition.contains(part));
        let group = groups
            .iter()
            .find(|group| condition(group, "Debug|x64"))
            .or_else(|| groups.iter().find(|group| condition(group, "Debug|")))
            .or_else(|| groups.first());
        let compile = group.and_then(|group| group.children().find(|node| node.has_tag_name("ClCompile")));
        let setting = |name: &str| -> &str {
            compile
                .and_then(|compile| compile.children().find(|node| node.has_tag_name(name)))
                .and_then(|node| node.text())
                .unwrap_or_default()
        };
        let list = |name: &str| {
            setting(name).split(';').map(str::trim).filter(|item| !item.is_empty() && !item.contains("%(")).collect::<Vec<_>>()
        };
        // MSVC's target, and its headers: a clangd that can't ask Visual
        // Studio's installer (a MinGW build) finds neither by itself.
        let target = match group.and_then(|group| group.attribute("Condition")) {
            Some(condition) if condition.contains("|Win32") => "i686",
            Some(condition) if condition.contains("|ARM64") => "aarch64",
            _ => "x86_64",
        };
        let mut flags = vec!["clang-cl".to_owned(), format!("--target={target}-pc-windows-msvc")];
        if let Some(tools) = msvc {
            flags.push("/vctoolsdir".to_owned());
            flags.push(tools.to_string_lossy().into_owned());
        }
        if let Some(version) = setting("LanguageStandard").trim().strip_prefix("stdcpp") {
            flags.push(format!("/std:c++{version}"));
        }
        if let Some(version) = setting("LanguageStandard_C").trim().strip_prefix("stdc") {
            flags.push(format!("/std:c{version}"));
        }
        flags.extend(list("AdditionalIncludeDirectories").into_iter().filter_map(expand).map(|dir| format!("/I{}", dir.display())));
        flags.extend(list("PreprocessorDefinitions").into_iter().map(|define| format!("/D{define}")));
        flags.extend(list("ForcedIncludeFiles").into_iter().filter_map(expand).map(|file| format!("/FI{}", file.display())));
        flags.extend(
            setting("AdditionalOptions")
                .split_whitespace()
                .filter(|option| KEPT_OPTIONS.iter().any(|kept| option.starts_with(kept)))
                .map(str::to_owned),
        );
        // Visual Studio's default exception model.
        if !flags.iter().any(|flag| flag.starts_with("/EH")) {
            flags.push("/EHsc".to_owned());
        }
        Some(Project { files, flags })
    }
}

/// The newest MSVC toolset of the Visual Studio installs
/// (`Microsoft Visual Studio/<release>/<edition>/VC/Tools/MSVC/<version>`).
fn msvc_tools() -> Option<PathBuf> {
    let mut found: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    for root in dove_os::paths::app_roots() {
        let Ok(releases) = std::fs::read_dir(root.join("Microsoft Visual Studio")) else {
            continue;
        };
        for release in releases.flatten() {
            let Ok(editions) = std::fs::read_dir(release.path()) else {
                continue;
            };
            for edition in editions.flatten() {
                let vc = edition.path().join("VC");
                let Ok(version) = std::fs::read_to_string(vc.join("Auxiliary").join("Build").join("Microsoft.VCToolsVersion.default.txt"))
                else {
                    continue;
                };
                let version = version.trim();
                let tools = vc.join("Tools").join("MSVC").join(version);
                if !version.is_empty() && tools.join("include").is_dir() {
                    found.push((version.split('.').filter_map(|part| part.parse().ok()).collect(), tools));
                }
            }
        }
    }
    found.into_iter().max_by(|a, b| a.0.cmp(&b.0)).map(|(_, tools)| tools)
}

/// The folder of the solution (`.sln`, `.slnx`) a project in `dir` belongs
/// to: the nearest folder holding one, up to `root`; else `root`.
fn solution_dir<'a>(dir: &'a Path, root: &'a Path) -> &'a Path {
    let mut at = Some(dir);
    while let Some(folder) = at {
        let has_solution = std::fs::read_dir(folder).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                Path::new(&entry.file_name())
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("sln") || ext.eq_ignore_ascii_case("slnx"))
            })
        });
        if has_solution {
            return folder;
        }
        if dove_os::paths::same_path(folder, root) {
            break;
        }
        at = folder.parent().filter(|parent| dove_os::paths::within(root, parent));
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn find<'a>(commands: &'a [Command], name: &str) -> &'a Command {
        commands.iter().find(|command| command.file.ends_with(name)).unwrap_or_else(|| panic!("no command for {name}: {commands:?}"))
    }

    /// CMake's Visual Studio generator: the project lists the sources by
    /// absolute path, in a namespace, with `%(…)` inheritance and quoted
    /// defines.
    #[test]
    fn a_cmake_visual_studio_build_gives_clang_cl_flags() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let src = root.join("src");
        write_file(&src.join("render/Box.cpp"), "");
        write_file(&src.join("main.cpp"), "");
        write_file(&src.join("render/Box.h"), "");
        // Added since CMake last ran: not in the project yet.
        write_file(&src.join("render/New.cpp"), "");
        write_file(&root.join("build/CMakeCache.txt"), "");
        write_file(&root.join("build/CMakeFiles/3.31/CompilerIdCXX/CMakeCXXCompilerId.cpp"), "");
        write_file(
            &root.join("build/ZERO_CHECK.vcxproj"),
            r#"<?xml version="1.0"?><Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003"></Project>"#,
        );
        let project = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Project DefaultTargets="Build" ToolsVersion="17.0" xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <ItemDefinitionGroup Condition="'$(Configuration)|$(Platform)'=='Release|x64'">
    <ClCompile><LanguageStandard>stdcpp17</LanguageStandard></ClCompile>
  </ItemDefinitionGroup>
  <ItemDefinitionGroup Condition="'$(Configuration)|$(Platform)'=='Debug|x64'">
    <ClCompile>
      <AdditionalIncludeDirectories>{src};%(AdditionalIncludeDirectories)</AdditionalIncludeDirectories>
      <AdditionalOptions>%(AdditionalOptions) /utf-8 /Zc:__cplusplus /W3 /MP</AdditionalOptions>
      <LanguageStandard>stdcpp20</LanguageStandard>
      <PreprocessorDefinitions>%(PreprocessorDefinitions);WIN32;NOMINMAX;SHADER_DIR=&quot;C:/x/shaders&quot;</PreprocessorDefinitions>
    </ClCompile>
  </ItemDefinitionGroup>
  <ItemGroup>
    <ClCompile Include="{box}" />
    <ClCompile Include="{main}" />
    <ClInclude Include="{header}" />
  </ItemGroup>
</Project>"#,
            src = src.display(),
            box = src.join("render/Box.cpp").display(),
            main = src.join("main.cpp").display(),
            header = src.join("render/Box.h").display(),
        );
        write_file(&root.join("build/Game.vcxproj"), &format!("\u{feff}{project}"));
        let msvc = Path::new("C:/VS/VC/Tools/MSVC/14.51");
        let commands = commands(root, true, Some(msvc));
        assert_eq!(commands.len(), 3, "{commands:?}");
        let flags = [
            "clang-cl".to_owned(),
            "--target=x86_64-pc-windows-msvc".to_owned(),
            "/vctoolsdir".to_owned(),
            msvc.to_string_lossy().into_owned(),
            "/std:c++20".to_owned(),
            format!("/I{}", src.display()),
            "/DWIN32".to_owned(),
            "/DNOMINMAX".to_owned(),
            "/DSHADER_DIR=\"C:/x/shaders\"".to_owned(),
            "/utf-8".to_owned(),
            "/Zc:__cplusplus".to_owned(),
            "/EHsc".to_owned(),
        ];
        let box_cpp = find(&commands, "Box.cpp");
        assert_eq!(box_cpp.arguments[..flags.len()], flags);
        assert_eq!(box_cpp.arguments.last().unwrap(), &src.join("render/Box.cpp").to_string_lossy());
        // The new file compiles as the project's others do.
        assert_eq!(find(&commands, "New.cpp").arguments[..flags.len()], flags);
    }

    /// A hand-made Visual Studio project: relative paths and MSBuild's
    /// folder macros, its solution one folder up.
    #[test]
    fn a_visual_studio_project_resolves_its_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("Game.sln"), "");
        write_file(&root.join("Engine/Engine.cpp"), "");
        write_file(
            &root.join("Engine/Engine.vcxproj"),
            r#"<Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <ItemDefinitionGroup Condition="'$(Configuration)|$(Platform)'=='Debug|Win32'">
    <ClCompile>
      <AdditionalIncludeDirectories>$(SolutionDir)third_party;include;$(VC_IncludePath)</AdditionalIncludeDirectories>
    </ClCompile>
  </ItemDefinitionGroup>
  <ItemGroup><ClCompile Include="Engine.cpp" /><ClCompile Include="gone.cpp" /></ItemGroup>
</Project>"#,
        );
        let commands = commands(root, true, None);
        assert_eq!(commands.len(), 1, "{commands:?}");
        let arguments = &find(&commands, "Engine.cpp").arguments;
        let third_party = root.join("third_party");
        assert_eq!(
            arguments[..5],
            [
                "clang-cl".to_owned(),
                "--target=i686-pc-windows-msvc".to_owned(),
                format!("/I{}", third_party.display()),
                format!("/I{}", root.join("Engine").join("include").display()),
                "/EHsc".to_owned()
            ]
        );
    }

    /// No Visual Studio project: the usual include folders and the
    /// standard CMake asks for, C files with `clang`; build and hidden
    /// folders left out.
    #[test]
    fn without_a_build_the_usual_folders_are_included() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(
            &root.join("CMakeLists.txt"),
            "project(x)\nset(CMAKE_CXX_STANDARD 20) # newest\ntarget_compile_features(x PRIVATE c_std_11)\n",
        );
        write_file(&root.join("src/a/b.cpp"), "");
        write_file(&root.join("src/c.c"), "");
        write_file(&root.join("build/gen.cpp"), "");
        write_file(&root.join(".git/x.cpp"), "");
        write_file(&root.join("node_modules/y/z.cc"), "");
        let commands = commands(root, true, None);
        assert_eq!(commands.len(), 2, "{commands:?}");
        let (top, src) = (format!("-I{}", root.display()), format!("-I{}", root.join("src").display()));
        let b = find(&commands, "b.cpp");
        assert_eq!(b.arguments[..4], ["clang++".to_owned(), "-std=c++20".to_owned(), top.clone(), src.clone()]);
        let c = find(&commands, "c.c");
        assert_eq!(c.arguments[..4], ["clang".to_owned(), "-std=c11".to_owned(), top, src]);
    }

    #[test]
    fn nothing_to_compile_makes_no_database() {
        let dir = tempfile::tempdir().unwrap();
        write_file(&dir.path().join("main.rs"), "");
        assert!(commands(dir.path(), true, None).is_empty());
    }

    #[test]
    fn the_database_is_rewritten_only_when_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("db");
        let commands = [Command { file: dir.path().join("a.cpp"), arguments: vec!["clang++".into(), "a.cpp".into()] }];
        write(&out, dir.path(), &commands).unwrap();
        let path = out.join("compile_commands.json");
        let entries: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(entries[0]["arguments"], json!(["clang++", "a.cpp"]));
        assert_eq!(entries[0]["directory"], json!(dir.path().to_string_lossy()));
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&out, dir.path(), &commands).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }

    #[test]
    fn each_project_has_its_own_folder() {
        let a = dir_for(Path::new("C:/code/My Game")).unwrap();
        let b = dir_for(Path::new("C:/code/other/My Game")).unwrap();
        assert_ne!(a, b);
        assert!(a.file_name().unwrap().to_string_lossy().starts_with("My_Game-"));
        assert!(a.ends_with(Path::new("clangd").join(a.file_name().unwrap())));
    }

    /// A cross-platform project shipping a Visual Studio build (zlib's
    /// `contrib/vstudio`): off Windows its MSVC flags describe no compile.
    #[test]
    fn without_visual_studio_its_projects_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("src/x.cpp"), "");
        write_file(
            &root.join("vstudio/x.vcxproj"),
            r#"<Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <ItemDefinitionGroup Condition="'$(Configuration)|$(Platform)'=='Debug|x64'">
    <ClCompile><PreprocessorDefinitions>WIN32</PreprocessorDefinitions></ClCompile>
  </ItemDefinitionGroup>
  <ItemGroup><ClCompile Include="..\src\x.cpp" /></ItemGroup>
</Project>"#,
        );
        let commands = commands(root, false, None);
        assert_eq!(commands.len(), 1, "{commands:?}");
        let arguments = &find(&commands, "x.cpp").arguments;
        assert_eq!(arguments[0], "clang++");
        assert!(!arguments.iter().any(|flag| flag.contains("msvc") || flag == "/DWIN32"), "{arguments:?}");
    }

    /// A Visual Studio project none of whose files is there gives the
    /// other sources nothing.
    #[test]
    fn a_project_whose_files_are_missing_gives_no_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("src/x.cpp"), "");
        write_file(
            &root.join("x.vcxproj"),
            r#"<Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <ItemGroup><ClCompile Include="gone\nowhere.cpp" /></ItemGroup>
</Project>"#,
        );
        let commands = commands(root, true, None);
        assert_eq!(commands.len(), 1, "{commands:?}");
        assert_eq!(find(&commands, "x.cpp").arguments[0], "clang++");
    }

    #[test]
    fn clangd_finds_a_setup_above_a_source_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = root.join("lib/src/a.c");
        write_file(&source, "");
        let sources = [source];
        assert!(!clangd_finds_setup(&sources), "nothing yet");
        // A database beside the sources, not above them, is not clangd's.
        write_file(&root.join("other/compile_commands.json"), "[]");
        assert!(!clangd_finds_setup(&sources));
        write_file(&root.join("lib/compile_flags.txt"), "-DX\n");
        assert!(clangd_finds_setup(&sources), "compile_flags.txt");
        std::fs::remove_file(root.join("lib/compile_flags.txt")).unwrap();
        write_file(&root.join(".clangd"), "CompileFlags:\n  CompilationDatabase: builddir\n");
        assert!(clangd_finds_setup(&sources), "Meson's .clangd");
        std::fs::remove_file(root.join(".clangd")).unwrap();
        write_file(&root.join("lib/build/compile_commands.json"), "[]");
        assert!(clangd_finds_setup(&sources), "a build folder above it");
    }

    #[test]
    fn third_party_vendor_and_nested_build_dirs_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("src/app.cpp"), "");
        write_file(&root.join("third_party/zlib/deflate.c"), "");
        write_file(&root.join("vendor/fmt/format.cc"), "");
        write_file(&root.join("vcpkg_installed/x64/lib.cpp"), "");
        write_file(&root.join("sub/cmake-build-debug/gen.cpp"), "");

        let commands = commands(root, false, None);
        assert_eq!(commands.len(), 1, "only project sources should be indexed: {commands:?}");
        assert!(commands[0].file.ends_with("app.cpp"));
    }
}
