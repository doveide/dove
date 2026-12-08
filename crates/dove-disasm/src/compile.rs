//! Asking the compiler about the code: its LLVM IR, its optimisation
//! remarks ("loop not vectorized: …"), and a build with other options to
//! compare against.
//!
//! C and C++ use the file's entry in `compile_commands.json` (clang for IR
//! and remarks, GCC for remarks through `-fopt-info`); Rust goes through
//! `cargo rustc` in a target folder of its own (so the user's build stays
//! untouched); Go through `go build -gcflags` (inlining, escapes and the
//! bounds checks the compiler kept).

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::Deserialize;

use crate::{
    binary::{self, Binary, Function},
    process::{self, Cancel, RunError},
};

/// A C/C++ file's compile command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileCommand {
    pub directory: PathBuf,
    pub args: Vec<String>,
    pub file: PathBuf,
}

/// Which compiler a C/C++ command runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CCompiler {
    Clang,
    /// clang-cl (MSVC-style arguments).
    ClangCl,
    Gcc,
    Msvc,
}

/// How to compile the code a function came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    C { command: CompileCommand, compiler: CCompiler },
    Cargo {
        root: PathBuf,
        /// `["-p", "pkg", "--lib"]` or `["--bin", "name"]`.
        selection: Vec<String>,
        /// The crate's name as rustc writes files (`disasm_rust`).
        crate_name: String,
        /// "dev", "release" or a custom profile.
        profile: String,
    },
    Go { root: PathBuf, package: String },
}

impl Source {
    /// Whether the compiler speaks LLVM IR.
    pub fn has_ir(&self) -> bool {
        match self {
            Source::C { compiler, .. } => matches!(compiler, CCompiler::Clang | CCompiler::ClangCl),
            Source::Cargo { .. } => true,
            Source::Go { .. } => false,
        }
    }

    /// Why there is no IR, for the disabled segment's tooltip.
    pub fn no_ir_reason(&self) -> Option<&'static str> {
        match self {
            Source::C { compiler: CCompiler::Gcc, .. } => Some("GCC does not produce LLVM IR"),
            Source::C { compiler: CCompiler::Msvc, .. } => Some("MSVC does not produce LLVM IR"),
            Source::Go { .. } => Some("Go does not compile through LLVM"),
            _ => None,
        }
    }

    pub fn has_remarks(&self) -> bool {
        !matches!(self, Source::C { compiler: CCompiler::Msvc, .. })
    }

    /// The comparison builds this source offers, the button's first.
    pub fn variants(&self, current_flags: &str) -> Vec<Variant> {
        match self {
            Source::Go { .. } => Vec::new(),
            Source::C { compiler: CCompiler::Msvc, .. } => Vec::new(),
            _ => {
                let at_o3 = current_flags.contains("-O3") || current_flags.contains("opt-level=3");
                let mut variants = if at_o3 {
                    vec![Variant::Native, Variant::O2]
                } else {
                    vec![Variant::O3, Variant::Native]
                };
                if matches!(self, Source::Cargo { .. }) {
                    variants.retain(|variant| *variant != Variant::O2 || at_o3);
                }
                variants
            }
        }
    }
}

/// A build to compare against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Variant {
    O3,
    O2,
    /// Every instruction set the host CPU has.
    Native,
}

impl Variant {
    /// "-O3", or rustc's spelling.
    pub fn label(self, rust: bool) -> &'static str {
        match (self, rust) {
            (Variant::O3, false) => "-O3",
            (Variant::O2, false) => "-O2",
            (Variant::Native, false) => "-march=native",
            (Variant::O3, true) => "opt-level=3",
            (Variant::O2, true) => "opt-level=2",
            (Variant::Native, true) => "target-cpu=native",
        }
    }
}

#[derive(Deserialize)]
struct Entry {
    directory: String,
    file: String,
    #[serde(default)]
    arguments: Option<Vec<String>>,
    #[serde(default)]
    command: Option<String>,
}

/// `compile_commands.json` in the project or its build folders.
fn compile_databases(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let direct = root.join("compile_commands.json");
    if direct.is_file() {
        found.push(direct);
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path().join("compile_commands.json");
            if path.is_file() {
                found.push(path);
            }
        }
    }
    found
}

/// Split a shell command line (double quotes group; on Windows backslashes
/// are path separators, elsewhere they escape).
pub fn split_command(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if !cfg!(windows) || chars.peek() == Some(&'"') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    any = true;
                }
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    args.push(std::mem::take(&mut current));
                    any = false;
                }
            }
            c => {
                current.push(c);
                any = true;
            }
        }
    }
    if any {
        args.push(current);
    }
    args
}

/// The compile command of `source` from the project's compilation database.
pub fn find_compile_command(root: &Path, source: &Path) -> Option<CompileCommand> {
    let wanted = binary::normalize(source);
    for database in compile_databases(root) {
        let Ok(text) = std::fs::read_to_string(&database) else {
            continue;
        };
        let Ok(entries) = serde_json::from_str::<Vec<Entry>>(&text) else {
            continue;
        };
        for entry in entries {
            let directory = PathBuf::from(&entry.directory);
            let file = directory.join(&entry.file);
            if binary::normalize(&file) != wanted {
                continue;
            }
            let args = match (entry.arguments, entry.command) {
                (Some(arguments), _) => arguments,
                (None, Some(command)) => split_command(&command),
                (None, None) => continue,
            };
            return Some(CompileCommand { directory, args, file });
        }
    }
    None
}

/// Which compiler `program` is (asking it when its name doesn't say).
pub fn c_compiler(program: &str) -> CCompiler {
    let name = Path::new(program)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name == "clang-cl" {
        return CCompiler::ClangCl;
    }
    if name.starts_with("clang") {
        return CCompiler::Clang;
    }
    if name == "cl" {
        return CCompiler::Msvc;
    }
    // cc, c++, gcc, g++, x86_64-w64-mingw32-g++: ask.
    if let Ok(output) = process::run(process::hidden(program).arg("--version"), None, &Cancel::new())
        && output.stdout.to_lowercase().contains("clang")
    {
        return CCompiler::Clang;
    }
    CCompiler::Gcc
}

/// The command's arguments without its output, dependency-file and
/// optimisation options (`-o x`, `-c`, `-MD -MF x`, and `-O*` when
/// `drop_opt`).
fn base_args(args: &[String], drop_opt: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip_next = false;
    for arg in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        match arg.as_str() {
            "-o" | "-MF" | "-MT" | "-MQ" => {
                skip_next = true;
                continue;
            }
            "-c" | "/c" | "-MD" | "-MMD" | "-S" | "-E" => continue,
            _ => {}
        }
        if (arg.starts_with("-o") && arg.len() > 2 && !arg.starts_with("-objc"))
            || arg.starts_with("/Fo")
            || arg.starts_with("-Fo")
            || arg.starts_with("/Fd")
        {
            continue;
        }
        if drop_opt && (arg.starts_with("-O") || arg.starts_with("/O")) {
            continue;
        }
        out.push(arg.clone());
    }
    out
}

/// A temporary file under dove's cache folder.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("dove-disasm");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

fn run_in(dir: &Path, program: &str, args: &[String], cancel: &Cancel) -> Result<process::Output, String> {
    let mut command = process::hidden(program);
    command.args(args).current_dir(dir);
    process::run(&mut command, None, cancel).map_err(|err| match err {
        RunError::Cancelled => "Cancelled".to_owned(),
        RunError::Spawn(message) => message,
    })
}

/// One optimisation remark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remark {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub kind: RemarkKind,
    /// The pass ("loop-vectorize", "inline", "bce").
    pub pass: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemarkKind {
    /// An optimisation applied.
    Passed,
    /// One that could not be.
    Missed,
    /// Why (the analysis behind a missed one).
    Analysis,
}

impl Remark {
    /// Whether the remark is about `path` (compared by name and, when the
    /// remark's path is absolute, fully).
    pub fn is_for(&self, path: &Path) -> bool {
        let remark = Path::new(&self.file);
        if remark.is_absolute() {
            return binary::normalize(remark) == binary::normalize(path);
        }
        let wanted = binary::normalize(path);
        let tail = binary::normalize(remark);
        wanted.ends_with(&format!("/{}", tail.trim_start_matches("./"))) || wanted == tail
    }
}

/// `path:line:col: rest` with a Windows drive letter allowed in the path.
fn split_location(line: &str) -> Option<(String, u32, u32, &str)> {
    let bytes = line.as_bytes();
    let mut search = 0;
    while let Some(found) = line[search..].find(':') {
        let colon = search + found;
        search = colon + 1;
        // Skip "C:" drive letters.
        if colon == 1 && bytes[0].is_ascii_alphabetic() {
            continue;
        }
        let rest = &line[colon + 1..];
        let line_digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if line_digits == 0 || rest.as_bytes().get(line_digits) != Some(&b':') {
            continue;
        }
        let after = &rest[line_digits + 1..];
        let col_digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let (col, message) = if col_digits > 0 && after.as_bytes().get(col_digits) == Some(&b':') {
            (after[..col_digits].parse().unwrap_or(0), &after[col_digits + 1..])
        } else {
            (0, after)
        };
        let number = rest[..line_digits].parse().ok()?;
        return Some((line[..colon].to_owned(), number, col, message.trim()));
    }
    None
}

/// clang's `-Rpass*` diagnostics and GCC's `-fopt-info` lines.
pub fn parse_c_remarks(stderr: &str) -> Vec<Remark> {
    let mut remarks = Vec::new();
    for line in stderr.lines() {
        let Some((file, number, col, rest)) = split_location(line) else {
            continue;
        };
        // clang: "remark: loop not vectorized [-Rpass-missed=loop-vectorize]".
        if let Some(body) = rest.strip_prefix("remark:") {
            let body = body.trim();
            let (message, flag) = match body.rfind(" [-R") {
                Some(open) => (&body[..open], body[open + 2..].trim_end_matches(']')),
                None => (body, ""),
            };
            let (kind, pass) = if let Some(pass) = flag.strip_prefix("-Rpass-missed=") {
                (RemarkKind::Missed, pass)
            } else if let Some(pass) = flag.strip_prefix("-Rpass-analysis=") {
                (RemarkKind::Analysis, pass)
            } else if let Some(pass) = flag.strip_prefix("-Rpass=") {
                (RemarkKind::Passed, pass)
            } else {
                (RemarkKind::Analysis, "")
            };
            remarks.push(Remark {
                file,
                line: number,
                col,
                kind,
                pass: pass.to_owned(),
                message: message.trim().to_owned(),
            });
            continue;
        }
        // GCC: "optimized: loop vectorized using 32 byte vectors".
        for (prefix, kind) in [
            ("optimized:", RemarkKind::Passed),
            ("missed:", RemarkKind::Missed),
            ("note:", RemarkKind::Analysis),
        ] {
            if let Some(message) = rest.strip_prefix(prefix) {
                remarks.push(Remark {
                    file: file.clone(),
                    line: number,
                    col,
                    kind,
                    pass: "vect".to_owned(),
                    message: message.trim().to_owned(),
                });
                break;
            }
        }
    }
    remarks
}

/// rustc's `-C remark` notes: "note: optimization missed for loop-vectorize
/// at src/main.rs:7:5: loop not vectorized".
pub fn parse_rust_remarks(stderr: &str) -> Vec<Remark> {
    let mut remarks = Vec::new();
    for line in stderr.lines() {
        let Some(rest) = line.trim().strip_prefix("note: optimization ") else {
            continue;
        };
        let (kind, rest) = if let Some(rest) = rest.strip_prefix("remark for ") {
            (RemarkKind::Passed, rest)
        } else if let Some(rest) = rest.strip_prefix("missed for ") {
            (RemarkKind::Missed, rest)
        } else if let Some(rest) = rest.strip_prefix("analysis for ") {
            (RemarkKind::Analysis, rest)
        } else {
            continue;
        };
        let Some((pass, location)) = rest.split_once(" at ") else {
            continue;
        };
        let Some((file, number, col, message)) = split_location(location) else {
            continue;
        };
        remarks.push(Remark {
            file,
            line: number,
            col,
            kind,
            pass: pass.trim().to_owned(),
            message: message.to_owned(),
        });
    }
    remarks
}

/// Go's `-m` and bounds-check diagnostics.
pub fn parse_go_remarks(stderr: &str) -> Vec<Remark> {
    let mut remarks = Vec::new();
    for line in stderr.lines() {
        if line.starts_with('#') {
            continue;
        }
        let Some((file, number, col, message)) = split_location(line) else {
            continue;
        };
        let (kind, pass) = if message.starts_with("Found IsInBounds") || message.starts_with("Found IsSliceInBounds") {
            (RemarkKind::Missed, "bce")
        } else if message.starts_with("can inline") || message.starts_with("inlining call") {
            (RemarkKind::Passed, "inline")
        } else if message.contains("escapes to heap") || message.contains("moved to heap") {
            (RemarkKind::Missed, "escape")
        } else if message.starts_with("cannot inline") {
            (RemarkKind::Missed, "inline")
        } else {
            (RemarkKind::Analysis, "")
        };
        let message = match pass {
            "bce" => "bounds check kept".to_owned(),
            _ => message.to_owned(),
        };
        remarks.push(Remark {
            file,
            line: number,
            col,
            kind,
            pass: pass.to_owned(),
            message,
        });
    }
    remarks
}

/// A remark in a few words for the editor's line pill ("not vectorized:
/// branch"), for the remarks worth a pill (missed vectorization).
pub fn short_remark(remark: &Remark) -> Option<String> {
    let message = remark.message.to_lowercase();
    if !(message.contains("not vectorized") || message.contains("couldn't vectorize") || message.contains("not vectorize"))
    {
        return None;
    }
    let reason = if message.contains("control flow") || message.contains("branch") || message.contains("if-convert") {
        "branch"
    } else if message.contains("reduction") || message.contains("reorder floating-point") || message.contains("fast-math") {
        "fp reduction order"
    } else if message.contains("call") {
        "call"
    } else if message.contains("dependen") || message.contains("unsafe") {
        "memory dependency"
    } else if message.contains("trip count") || message.contains("loop count") || message.contains("number of iterations") {
        "unknown trip count"
    } else if message.contains("cost") || message.contains("not beneficial") {
        "not profitable"
    } else if message.contains("bounds") {
        "unknown bounds"
    } else {
        return Some("not vectorized".to_owned());
    };
    Some(format!("not vectorized: {reason}"))
}

/// Where to compile `function` of `binary` from, given the source file its
/// lines come from and the project folder.
pub fn source_for(root: &Path, binary: &Binary, function: &Function, source_file: &Path) -> Option<Source> {
    let extension = source_file
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "rs" => cargo_source(root, binary, function),
        "go" => {
            let dir = source_file.parent()?;
            let relative = dir.strip_prefix(root).ok()?;
            let package = format!("./{}", relative.to_string_lossy().replace('\\', "/"));
            Some(Source::Go {
                root: root.to_path_buf(),
                package: package.trim_end_matches('/').to_owned().replace("./.", "."),
            })
        }
        _ => {
            let command = find_compile_command(root, source_file)?;
            let compiler = c_compiler(command.args.first()?);
            Some(Source::C { command, compiler })
        }
    }
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    target_directory: String,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    targets: Vec<CargoTarget>,
}

#[derive(Deserialize)]
struct CargoTarget {
    name: String,
    kind: Vec<String>,
}

fn cargo_source(root: &Path, binary: &Binary, function: &Function) -> Option<Source> {
    let cargo = dove_os::paths::find_program("cargo")?;
    let output = process::run(
        process::hidden(&cargo)
            .args(["metadata", "--no-deps", "--format-version", "1"])
            .current_dir(root),
        None,
        &Cancel::new(),
    )
    .ok()?;
    let metadata: Metadata = serde_json::from_str(&output.stdout).ok()?;
    // target/<profile dir>/<bin>: "debug" is the dev profile.
    let profile_dir = binary.path.parent()?.file_name()?.to_string_lossy().into_owned();
    let profile = match profile_dir.as_str() {
        "debug" => "dev".to_owned(),
        other => other.to_owned(),
    };
    let _ = metadata.target_directory;
    let crate_name = function.name.split("::").next()?.trim_start_matches('<').to_owned();
    let bin_stem = binary.path.file_stem()?.to_string_lossy().into_owned();
    for package in &metadata.packages {
        for target in &package.targets {
            let target_crate = target.name.replace('-', "_");
            if target_crate != crate_name {
                continue;
            }
            let selection = if target.kind.iter().any(|kind| kind == "bin") {
                vec!["-p".into(), package.name.clone(), "--bin".into(), target.name.clone()]
            } else if target.kind.iter().any(|kind| kind.ends_with("lib")) {
                vec!["-p".into(), package.name.clone(), "--lib".into()]
            } else {
                continue;
            };
            return Some(Source::Cargo {
                root: root.to_path_buf(),
                selection,
                crate_name: target_crate,
                profile,
            });
        }
    }
    // Generic code of a dependency instantiated in the binary: compile the
    // binary's own crate.
    let package = metadata
        .packages
        .iter()
        .find(|package| package.targets.iter().any(|target| target.name == bin_stem))?;
    Some(Source::Cargo {
        root: root.to_path_buf(),
        selection: vec!["-p".into(), package.name.clone(), "--bin".into(), bin_stem.clone()],
        crate_name: bin_stem.replace('-', "_"),
        profile,
    })
}

/// The folder dove's cargo builds use, apart from the user's.
fn cargo_target_dir(root: &Path, purpose: &str) -> PathBuf {
    root.join("target").join(format!("dove-{purpose}"))
}

fn profile_dir(profile: &str) -> &str {
    if profile == "dev" { "debug" } else { profile }
}

fn cargo_rustc(
    root: &Path,
    selection: &[String],
    profile: &str,
    target_dir: &Path,
    rustc_args: &[&str],
    cancel: &Cancel,
) -> Result<process::Output, String> {
    let cargo = dove_os::paths::find_program("cargo").ok_or("cargo is not installed")?;
    let mut args: Vec<String> = vec!["rustc".into(), "--profile".into(), profile.into()];
    args.extend(selection.iter().cloned());
    args.push("--target-dir".into());
    args.push(target_dir.to_string_lossy().into_owned());
    args.push("--".into());
    args.extend(rustc_args.iter().map(|arg| (*arg).to_owned()));
    let output = run_in(root, &cargo.to_string_lossy(), &args, cancel)?;
    if !output.success {
        let error = output
            .stderr
            .lines()
            .find(|line| line.starts_with("error"))
            .unwrap_or("cargo rustc failed")
            .to_owned();
        return Err(error);
    }
    Ok(output)
}

/// The compiler's optimisation remarks for the source's translation unit
/// (or crate, or package).
pub fn remarks(source: &Source, cancel: &Cancel) -> Result<Vec<Remark>, String> {
    match source {
        Source::C { command, compiler } => {
            let mut args = base_args(&command.args, false);
            let object = scratch("remarks.o");
            match compiler {
                CCompiler::Clang | CCompiler::ClangCl => {
                    let passes = "loop-vectorize|slp-vectorizer|loop-unroll|licm|inline|gvn";
                    if *compiler == CCompiler::ClangCl {
                        args.push("/c".into());
                        args.push(format!("/Fo{}", object.display()));
                    } else {
                        args.extend(["-c".into(), "-o".into(), object.to_string_lossy().into_owned()]);
                    }
                    if !args.iter().any(|arg| arg.starts_with("-g") || arg.starts_with("/Z")) {
                        args.push("-gline-tables-only".into());
                    }
                    args.push(format!("-Rpass={passes}"));
                    args.push(format!("-Rpass-missed={passes}"));
                    args.push("-Rpass-analysis=loop-vectorize".into());
                }
                CCompiler::Gcc => {
                    args.extend(["-c".into(), "-o".into(), object.to_string_lossy().into_owned()]);
                    args.push("-fopt-info-vec-all".into());
                    args.push("-fopt-info-loop-optimized".into());
                    args.push("-fopt-info-inline-optimized".into());
                }
                CCompiler::Msvc => return Err("MSVC writes no optimisation remarks dove can read".into()),
            }
            let output = run_in(&command.directory, &command.args[0], &args, cancel)?;
            if !output.success {
                return Err(crate::objdump::first_line(&output.stderr, "The compiler failed"));
            }
            let _ = std::fs::remove_file(&object);
            Ok(parse_c_remarks(&output.stderr))
        }
        Source::Cargo {
            root,
            selection,
            crate_name,
            profile,
        } => {
            let target_dir = cargo_target_dir(root, "remarks");
            let output = cargo_rustc(
                root,
                selection,
                profile,
                &target_dir,
                &[
                    "-C",
                    "remark=loop-vectorize,slp-vectorizer,loop-unroll,licm,inline",
                    "-C",
                    "debuginfo=1",
                ],
                cancel,
            )?;
            // cargo replays nothing for a fresh crate: keep the last run's.
            let cache = target_dir.join(format!("{crate_name}.remarks.txt"));
            let remarks = parse_rust_remarks(&output.stderr);
            if output.stderr.contains("Compiling") {
                let _ = std::fs::write(&cache, &output.stderr);
                Ok(remarks)
            } else {
                Ok(std::fs::read_to_string(&cache)
                    .map(|text| parse_rust_remarks(&text))
                    .unwrap_or(remarks))
            }
        }
        Source::Go { root, package } => {
            let go = dove_os::paths::find_program("go").ok_or("go is not installed")?;
            let out = scratch(&dove_os::paths::exe("go-remarks"));
            let args = vec![
                "build".to_owned(),
                "-gcflags=-m -d=ssa/check_bce/debug=1".to_owned(),
                "-o".to_owned(),
                out.to_string_lossy().into_owned(),
                package.clone(),
            ];
            let output = run_in(root, &go.to_string_lossy(), &args, cancel)?;
            let _ = std::fs::remove_file(&out);
            Ok(parse_go_remarks(&output.stderr))
        }
    }
}

/// A line of IR: its text (debug attachments removed) and the source line
/// its `!dbg` location names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrLine {
    pub text: String,
    pub line: Option<u32>,
}

/// `function`'s LLVM IR.
pub fn llvm_ir(source: &Source, function: &Function, cancel: &Cancel) -> Result<Vec<IrLine>, String> {
    let text = match source {
        Source::C { command, compiler } => {
            let mut args = base_args(&command.args, false);
            let out = scratch("function.ll");
            match compiler {
                CCompiler::Clang => {
                    args.extend(["-S".into(), "-emit-llvm".into(), "-o".into(), out.to_string_lossy().into_owned()]);
                }
                CCompiler::ClangCl => {
                    args.extend([
                        "/clang:-S".into(),
                        "/clang:-emit-llvm".into(),
                        "/clang:-o".into(),
                        format!("/clang:{}", out.display()),
                    ]);
                }
                _ => return Err(source.no_ir_reason().unwrap_or("No LLVM IR").to_owned()),
            }
            let output = run_in(&command.directory, &command.args[0], &args, cancel)?;
            if !output.success {
                return Err(crate::objdump::first_line(&output.stderr, "The compiler failed"));
            }
            let text = std::fs::read_to_string(&out).map_err(|err| err.to_string())?;
            let _ = std::fs::remove_file(&out);
            text
        }
        Source::Cargo {
            root,
            selection,
            crate_name,
            profile,
        } => {
            let target_dir = cargo_target_dir(root, "ir");
            let started = SystemTime::now();
            cargo_rustc(
                root,
                selection,
                profile,
                &target_dir,
                &["--emit=llvm-ir,link", "-C", "codegen-units=1"],
                cancel,
            )?;
            let deps = target_dir.join(profile_dir(profile)).join("deps");
            let file = newest_with(&deps, &format!("{crate_name}-"), "ll").ok_or("rustc wrote no IR")?;
            let _ = started;
            std::fs::read_to_string(file).map_err(|err| err.to_string())?
        }
        Source::Go { .. } => return Err(source.no_ir_reason().unwrap_or("No LLVM IR").to_owned()),
    };
    extract_function(&text, function).ok_or_else(|| format!("{} is not in the IR (inlined away?)", function.name))
}

/// The newest `prefix*.extension` in `dir`.
fn newest_with(dir: &Path, prefix: &str, extension: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == extension)
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(prefix))
        })
        .max_by_key(|path| std::fs::metadata(path).and_then(|meta| meta.modified()).ok())
}

/// Whether the IR name `symbol` is `function`: its mangled symbol, else
/// every segment of its path in mangled (`<len><name>`) form, in order.
fn names_function(symbol: &str, function: &Function) -> bool {
    if let Some(mangled) = &function.symbol
        && (symbol == mangled || symbol.trim_start_matches('_') == mangled.trim_start_matches('_'))
    {
        return true;
    }
    // "render::Queue::submit(render::Cmd)": the path before the arguments
    // and generics.
    let path = function.name.split('(').next().unwrap_or(&function.name);
    let mut depth = 0;
    let mut plain = String::new();
    for ch in path.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth -= 1,
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let segments: Vec<&str> = plain
        .split("::")
        .map(str::trim)
        .filter(|segment| !segment.is_empty() && !segment.starts_with('{'))
        .collect();
    if segments.is_empty() {
        return symbol == function.name;
    }
    let mut position = 0;
    for segment in segments {
        let encoded = format!("{}{segment}", segment.len());
        match symbol[position..].find(&encoded) {
            Some(found) => position += found + encoded.len(),
            None => return false,
        }
    }
    true
}

/// `function`'s `define … { … }` out of a module's IR, its `!dbg`
/// locations turned into source lines.
pub fn extract_function(module: &str, function: &Function) -> Option<Vec<IrLine>> {
    // !12 = !DILocation(line: 16, column: 9, scope: !5)
    let mut locations = std::collections::HashMap::new();
    for line in module.lines() {
        if let Some((id, rest)) = line.split_once(" = ")
            && id.starts_with('!')
            && let Some(rest) = rest.trim_start_matches("distinct ").strip_prefix("!DILocation(line: ")
        {
            let number: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(number) = number.parse::<u32>() {
                locations.insert(id.trim().to_owned(), number);
            }
        }
    }
    let lines: Vec<&str> = module.lines().collect();
    let start = lines.iter().position(|line| {
        line.starts_with("define ")
            && line
                .find('@')
                .map(|at| {
                    let name = &line[at + 1..];
                    let name = name.trim_start_matches('"');
                    let end = name.find(['(', '"']).unwrap_or(name.len());
                    &name[..end]
                })
                .is_some_and(|name| names_function(name, function))
    })?;
    let mut out = Vec::new();
    for line in &lines[start..] {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#dbg_") || trimmed.starts_with("call void @llvm.dbg.") {
            continue;
        }
        let mut text = (*line).to_owned();
        let mut source_line = None;
        if let Some(at) = text.find(", !dbg ") {
            let id: String = text[at + 7..].chars().take_while(|c| *c == '!' || c.is_ascii_digit()).collect();
            source_line = locations.get(&id).copied();
            text = format!("{}{}", &text[..at], &text[at + 7 + id.len()..]);
        }
        // Other attachments (", !tbaa !7", "!prof !3").
        while let Some(at) = text.find(", !") {
            let rest = &text[at + 3..];
            let end = rest
                .find(", !")
                .map(|next| at + 3 + next)
                .unwrap_or(text.len());
            // ", !prof !20": a name and a node.
            if text[at + 2..end].split_whitespace().count() <= 2 {
                text = format!("{}{}", &text[..at], &text[end..]);
            } else {
                break;
            }
        }
        if let Some(brace) = text.rfind(" !dbg !") {
            text.truncate(brace);
        }
        out.push(IrLine {
            text: text.trim_end().to_owned(),
            line: source_line,
        });
        if line.starts_with('}') {
            break;
        }
    }
    Some(out)
}

/// Build `source` as `variant` and return the object file it wrote.
pub fn compare_object(source: &Source, variant: Variant, cancel: &Cancel) -> Result<PathBuf, String> {
    match source {
        Source::C { command, compiler } => {
            let drop_opt = variant != Variant::Native;
            let mut args = base_args(&command.args, drop_opt);
            let object = scratch(&format!("compare-{variant:?}.o").to_lowercase());
            let flag = match (variant, compiler) {
                (Variant::O3, CCompiler::ClangCl) => "/O2",
                (Variant::O2, CCompiler::ClangCl) => "/O2",
                (Variant::Native, CCompiler::ClangCl) => "/clang:-march=native",
                (variant, _) => variant.label(false),
            };
            args.push(flag.to_owned());
            if !args.iter().any(|arg| arg.starts_with("-g") || arg.starts_with("/Z")) {
                args.push("-gline-tables-only".into());
            }
            if *compiler == CCompiler::ClangCl {
                args.push("/c".into());
                args.push(format!("/Fo{}", object.display()));
            } else {
                args.extend(["-c".into(), "-o".into(), object.to_string_lossy().into_owned()]);
            }
            let output = run_in(&command.directory, &command.args[0], &args, cancel)?;
            if !output.success {
                return Err(crate::objdump::first_line(&output.stderr, "The comparison build failed"));
            }
            Ok(object)
        }
        Source::Cargo {
            root,
            selection,
            crate_name,
            profile,
        } => {
            let target_dir = cargo_target_dir(root, &format!("compare-{variant:?}").to_lowercase());
            let flag = match variant {
                Variant::O3 => "opt-level=3",
                Variant::O2 => "opt-level=2",
                Variant::Native => "target-cpu=native",
            };
            cargo_rustc(
                root,
                selection,
                profile,
                &target_dir,
                &["--emit=obj,link", "-C", "codegen-units=1", "-C", flag, "-C", "debuginfo=1"],
                cancel,
            )?;
            let deps = target_dir.join(profile_dir(profile)).join("deps");
            newest_with(&deps, &format!("{crate_name}-"), "o").ok_or_else(|| "rustc wrote no object file".to_owned())
        }
        Source::Go { .. } => Err("Go builds have no optimisation levels to compare".into()),
    }
}

/// The optimisation flags a C/C++ command builds with ("-O2 -march=znver4").
pub fn c_flags(command: &CompileCommand) -> String {
    command
        .args
        .iter()
        .filter(|arg| {
            arg.starts_with("-O")
                || arg.starts_with("/O")
                || arg.starts_with("-march")
                || arg.starts_with("-mcpu")
                || arg.starts_with("-mtune")
                || arg.starts_with("/arch")
                || arg.starts_with("-ffast-math")
        })
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clang_remarks() {
        let stderr = "C:/kestrel/src/sim/particles.cpp:15:5: remark: loop not vectorized: control flow cannot be substituted for a select [-Rpass-analysis=loop-vectorize]
C:/kestrel/src/sim/particles.cpp:15:5: remark: loop not vectorized [-Rpass-missed=loop-vectorize]
/src/a.c:3:1: remark: 'f' inlined into 'g' with (cost=-15, threshold=337) at callsite g:1:10; [-Rpass=inline]
1 warning generated.";
        let remarks = parse_c_remarks(stderr);
        assert_eq!(remarks.len(), 3);
        assert_eq!(remarks[0].file, "C:/kestrel/src/sim/particles.cpp");
        assert_eq!((remarks[0].line, remarks[0].col), (15, 5));
        assert_eq!(remarks[0].kind, RemarkKind::Analysis);
        assert_eq!(remarks[0].pass, "loop-vectorize");
        assert_eq!(remarks[1].kind, RemarkKind::Missed);
        assert_eq!(remarks[2].kind, RemarkKind::Passed);
        assert_eq!(remarks[2].pass, "inline");
        assert_eq!(short_remark(&remarks[0]).as_deref(), Some("not vectorized: branch"));
        assert_eq!(short_remark(&remarks[2]), None);
        assert!(remarks[0].is_for(Path::new("C:/kestrel/src/sim/particles.cpp")));
    }

    #[test]
    fn gcc_remarks() {
        let stderr = "src/sum.c:4:17: optimized: loop vectorized using 32 byte vectors\nsrc/sum.c:9:5: missed: couldn't vectorize loop\n";
        let remarks = parse_c_remarks(stderr);
        assert_eq!(remarks.len(), 2);
        assert_eq!(remarks[0].kind, RemarkKind::Passed);
        assert_eq!(remarks[1].kind, RemarkKind::Missed);
        assert!(remarks[1].is_for(Path::new("/home/me/proj/src/sum.c")));
    }

    #[test]
    fn rust_remarks() {
        let stderr = "note: optimization missed for loop-vectorize at src\\main.rs:7:5: loop not vectorized: cannot prove it is safe to reorder floating-point operations
note: optimization remark for loop-unroll at /p/src/main.rs:20:9: unrolled loop by a factor of 4";
        let remarks = parse_rust_remarks(stderr);
        assert_eq!(remarks.len(), 2);
        assert_eq!(remarks[0].kind, RemarkKind::Missed);
        assert_eq!(remarks[0].file, "src\\main.rs");
        assert_eq!(remarks[0].line, 7);
        assert_eq!(short_remark(&remarks[0]).as_deref(), Some("not vectorized: fp reduction order"));
        assert_eq!(remarks[1].pass, "loop-unroll");
    }

    #[test]
    fn go_remarks() {
        let stderr = "# example.com/k\n./sum.go:6:6: can inline sum\n./sum.go:9:12: Found IsInBounds\n";
        let remarks = parse_go_remarks(stderr);
        assert_eq!(remarks.len(), 2);
        assert_eq!(remarks[1].message, "bounds check kept");
        assert_eq!(remarks[1].kind, RemarkKind::Missed);
    }

    #[test]
    fn commands_lose_their_outputs() {
        let args: Vec<String> = split_command(
            r#"clang++ -Isrc -O2 -g -MD -MF dep.d -o out/x.o -c "src/my file.cpp""#,
        );
        assert_eq!(args.last().map(String::as_str), Some("src/my file.cpp"));
        assert_eq!(base_args(&args, false), ["-Isrc", "-O2", "-g", "src/my file.cpp"]);
        assert_eq!(base_args(&args, true), ["-Isrc", "-g", "src/my file.cpp"]);
    }

    #[test]
    fn finds_functions_in_ir() {
        let module = r#"; ModuleID = 'p.cpp'
define dso_local noundef float @_Z12total_weightNSt3__14spanIK8ParticleLm18446744073709551615EEE(ptr %0, i64 %1) #0 !dbg !10 {
  %3 = icmp eq i64 %1, 0, !dbg !12
  #dbg_value(float 0.0, !15, !DIExpression(), !12)
  br i1 %3, label %10, label %4, !dbg !12, !prof !20
  ret float %9, !dbg !13
}
!12 = !DILocation(line: 15, column: 5, scope: !10)
!13 = !DILocation(line: 18, column: 5, scope: !10)
"#;
        let function = Function {
            name: "total_weight(std::span<Particle const>)".into(),
            symbol: None,
            addr: 0,
            size: 0,
        };
        let ir = extract_function(module, &function).unwrap();
        // define, icmp, br, ret and the closing brace; the #dbg_value record is dropped.
        assert_eq!(ir.len(), 5);
        assert_eq!(ir[4].text, "}");
        assert_eq!(ir[1].text, "  %3 = icmp eq i64 %1, 0");
        assert_eq!(ir[1].line, Some(15));
        assert_eq!(ir[2].text, "  br i1 %3, label %10, label %4");
        assert_eq!(ir[3].line, Some(18));
        let rust = Function {
            name: "disasm_rust::total_weight".into(),
            symbol: None,
            addr: 0,
            size: 0,
        };
        assert!(names_function("_ZN11disasm_rust12total_weight17h0123456789abcdefE", &rust));
        assert!(!names_function("_ZN11disasm_rust3dot17h0123456789abcdefE", &rust));
    }
}
