//! Which toolchains are installed: compilers, build tools, language servers,
//! formatters and debuggers for C/C++, Go and Rust.
//!
//! Tools are looked up on `PATH` and in the folders their installers use
//! (`~/.cargo/bin`, `~/go/bin`, `C:\Program Files\LLVM\bin`, …), then run with
//! their version flag under a short timeout. Every probe runs on its own
//! blocking thread, so [`detect`] takes about as long as the slowest tool.
//! No UI here: the settings sheet renders the result.

use std::{
    ffi::OsStr,
    io::Read as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use gpui_kit::SharedString;

/// How long a tool may take to print its version before it is killed.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Version output past this is ignored (a usage dump, not a version).
const MAX_OUTPUT: u64 = 64 * 1024;

/// One language's tools.
#[derive(Clone, Debug)]
pub struct Toolchain {
    /// "C / C++", "Go" or "Rust".
    pub name: &'static str,
    /// The compiler and its version, e.g. "clang 19.1.7" or "stable 1.91.1 · rustup".
    /// `None` when the compiler was not found.
    pub headline: Option<SharedString>,
    pub tools: Vec<Tool>,
}

impl Toolchain {
    /// Whether the language's compiler was found.
    pub fn detected(&self) -> bool {
        self.tools.first().is_some_and(Tool::found)
    }
}

/// One tool of a toolchain, found or not.
#[derive(Clone, Debug)]
pub struct Tool {
    /// The program that was found, or the preferred one when none was.
    pub name: SharedString,
    pub version: Option<SharedString>,
    /// The executable, when found.
    pub path: Option<PathBuf>,
}

impl Tool {
    pub fn found(&self) -> bool {
        self.path.is_some()
    }
}

/// How a tool reports its version.
#[derive(Clone, Copy)]
enum Query {
    /// Run it with these arguments and read the version from its output.
    Args(&'static [&'static str]),
    /// It has no version flag: read the module version Go embedded in the
    /// binary with `go version -m`.
    GoModule,
}

const VERSION_FLAG: Query = Query::Args(&["--version"]);

struct Probe {
    program: &'static str,
    query: Query,
}

/// The programs that can fill one role (named in a comment), in order of
/// preference.
struct Spec {
    probes: &'static [Probe],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Headline {
    /// "<compiler> <version>".
    Compiler,
    /// "<channel> <version>", plus "· rustup" when rustup manages it.
    Rust,
}

struct ChainSpec {
    name: &'static str,
    headline: Headline,
    /// The first spec is the compiler.
    specs: &'static [Spec],
}

static CHAINS: [ChainSpec; 3] = [
    ChainSpec {
        name: "C / C++",
        headline: Headline::Compiler,
        specs: &[
            Spec {
                // Compiler.
                probes: &[
                    Probe { program: "clang", query: VERSION_FLAG },
                    Probe { program: "gcc", query: VERSION_FLAG },
                    // MSVC prints its banner when run without arguments.
                    Probe { program: "cl", query: Query::Args(&[]) },
                ],
            },
            Spec {
                // Build system.
                probes: &[Probe { program: "cmake", query: VERSION_FLAG }],
            },
            Spec {
                // Build runner.
                probes: &[Probe { program: "ninja", query: VERSION_FLAG }],
            },
            Spec {
                // Language server.
                probes: &[Probe { program: "clangd", query: VERSION_FLAG }],
            },
            Spec {
                // Formatter.
                probes: &[Probe { program: "clang-format", query: VERSION_FLAG }],
            },
            Spec {
                // Debugger.
                probes: &[
                    Probe { program: "lldb-dap", query: VERSION_FLAG },
                    Probe { program: "gdb", query: VERSION_FLAG },
                ],
            },
        ],
    },
    ChainSpec {
        name: "Go",
        headline: Headline::Compiler,
        specs: &[
            Spec {
                // Compiler.
                probes: &[Probe { program: "go", query: Query::Args(&["version"]) }],
            },
            Spec {
                // Language server.
                probes: &[Probe { program: "gopls", query: Query::Args(&["version"]) }],
            },
            Spec {
                // Formatter.
                probes: &[Probe { program: "goimports", query: Query::GoModule }],
            },
            Spec {
                // Debugger.
                probes: &[Probe { program: "dlv", query: Query::Args(&["version"]) }],
            },
        ],
    },
    ChainSpec {
        name: "Rust",
        headline: Headline::Rust,
        specs: &[
            Spec {
                // Compiler.
                probes: &[Probe { program: "rustc", query: VERSION_FLAG }],
            },
            Spec {
                // Build system.
                probes: &[Probe { program: "cargo", query: VERSION_FLAG }],
            },
            Spec {
                // Toolchain manager.
                probes: &[Probe { program: "rustup", query: VERSION_FLAG }],
            },
            Spec {
                // Language server.
                probes: &[Probe { program: "rust-analyzer", query: VERSION_FLAG }],
            },
            Spec {
                // Formatter.
                probes: &[Probe { program: "rustfmt", query: VERSION_FLAG }],
            },
        ],
    },
];

/// Detect the installed toolchains. Blocking work runs on background
/// threads; await this from `cx.background_executor().spawn(..)`.
pub async fn detect() -> Vec<Toolchain> {
    let dirs: Arc<[PathBuf]> = search_dirs().into();
    let go: Option<Arc<Path>> = find("go", &dirs).map(Arc::from);

    // Start every probe before awaiting any, so they run concurrently.
    let pending: Vec<Vec<_>> = CHAINS
        .iter()
        .map(|chain| {
            chain
                .specs
                .iter()
                .map(|spec| {
                    let dirs = dirs.clone();
                    let go = go.clone();
                    smol::unblock(move || probe(spec, &dirs, go.as_deref()))
                })
                .collect()
        })
        .collect();

    let mut toolchains = Vec::with_capacity(CHAINS.len());
    for (chain, tasks) in CHAINS.iter().zip(pending) {
        let mut tools = Vec::with_capacity(tasks.len());
        for task in tasks {
            tools.push(task.await);
        }
        toolchains.push(Toolchain {
            name: chain.name,
            headline: headline(chain.headline, &tools),
            tools,
        });
    }
    toolchains
}

fn headline(kind: Headline, tools: &[Tool]) -> Option<SharedString> {
    let compiler = tools.first().filter(|tool| tool.found())?;
    let text = match (kind, compiler.version.as_deref()) {
        (Headline::Compiler, Some(version)) => format!("{} {version}", compiler.name),
        (Headline::Compiler, None) => compiler.name.to_string(),
        (Headline::Rust, version) => {
            let mut text = match version {
                Some(version) => {
                    let (channel, number) = rust_channel(version);
                    format!("{channel} {number}")
                }
                None => compiler.name.to_string(),
            };
            if tools.iter().any(|tool| tool.name.as_str() == "rustup" && tool.found()) {
                text.push_str(" · rustup");
            }
            text
        }
    };
    Some(text.into())
}

/// The release channel and version number of a rustc version such as
/// `1.91.1` (stable), `1.92.0-beta.3` or `1.93.0-nightly`.
fn rust_channel(version: &str) -> (&str, &str) {
    match version.split_once('-') {
        Some((number, suffix)) => {
            let channel = suffix.split('.').next().unwrap_or(suffix);
            (channel, number)
        }
        None => ("stable", version),
    }
}

/// Folders to look for tools in: `PATH` first, then the usual install
/// locations (a GUI launched before an installer ran has a stale `PATH`).
fn search_dirs() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();

    if let Some(cargo_home) = std::env::var_os("CARGO_HOME") {
        candidates.push(PathBuf::from(cargo_home).join("bin"));
    }
    if let Some(gobin) = std::env::var_os("GOBIN") {
        candidates.push(PathBuf::from(gobin));
    }
    if let Some(gopath) = std::env::var_os("GOPATH") {
        candidates.extend(std::env::split_paths(&gopath).map(|dir| dir.join("bin")));
    }
    if let Some(home) = dove_home::home_dir() {
        candidates.push(home.join(".cargo").join("bin"));
        candidates.push(home.join("go").join("bin"));
    }
    if cfg!(windows) {
        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        for folder in [r"LLVM\bin", r"CMake\bin", r"Go\bin"] {
            candidates.push(program_files.join(folder));
        }
    } else {
        for folder in ["/usr/local/go/bin", "/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"] {
            candidates.push(PathBuf::from(folder));
        }
    }

    let mut unique: Vec<PathBuf> = Vec::with_capacity(candidates.len());
    for dir in candidates {
        if dir.as_os_str().is_empty() || unique.iter().any(|seen| same_dir(seen, &dir)) {
            continue;
        }
        unique.push(dir);
    }
    unique
}

fn same_dir(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    } else {
        a == b
    }
}

/// The first executable named `program` in `dirs`.
fn find(program: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{program}.exe")
    } else {
        program.to_owned()
    };
    dirs.iter().map(|dir| dir.join(&file)).find(|path| path.is_file())
}

/// Where `program` is installed, looked up like the toolchain probes (on
/// `PATH`, then the usual install folders). On Windows npm and pip shims
/// (`.cmd`, `.bat`) count too. Touches the file system: call it off the
/// main thread.
pub fn find_program(program: &str) -> Option<PathBuf> {
    let dirs = search_dirs();
    if !cfg!(windows) {
        return find(program, &dirs);
    }
    dirs.iter()
        .flat_map(|dir| ["exe", "cmd", "bat"].map(|extension| dir.join(format!("{program}.{extension}"))))
        .find(|path| path.is_file())
}

/// Where `program` is installed (as [`find_program`] finds it) and the
/// version it prints for `args`, when it runs. `None` when it is missing or
/// doesn't run, like the Microsoft Store's `python.exe` stub. Blocking.
pub fn probe_program(program: &str, args: &[&str]) -> Option<(PathBuf, Option<String>)> {
    let path = find_program(program)?;
    let output = run(&path, args)?;
    output.usable().then(|| {
        let version = parse_version(&output.text);
        (path, version)
    })
}

/// Find the first available program for `spec` and read its version.
fn probe(spec: &Spec, dirs: &[PathBuf], go: Option<&Path>) -> Tool {
    for candidate in spec.probes {
        let Some(path) = find(candidate.program, dirs) else {
            continue;
        };
        let version = match candidate.query {
            Query::Args(args) => match run(&path, args) {
                Some(output) if output.usable() => parse_version(&output.text),
                // Present but not runnable, e.g. a rustup proxy whose
                // component is not installed: try the next candidate.
                _ => continue,
            },
            Query::GoModule => go
                .and_then(|go| run(go, &[OsStr::new("version"), OsStr::new("-m"), path.as_os_str()]))
                .filter(|output| output.success)
                .and_then(|output| parse_go_module_version(&output.text)),
        };
        return Tool {
            name: SharedString::new_static(candidate.program),
            version: version.map(SharedString::from),
            path: Some(path),
        };
    }
    Tool {
        name: SharedString::new_static(spec.probes[0].program),
        version: None,
        path: None,
    }
}

struct Output {
    success: bool,
    /// stdout and stderr, interleaved as written.
    text: String,
}

impl Output {
    /// Whether the tool ran: it exited cleanly, or printed a version without
    /// an error (MSVC's `cl` exits non-zero when given no input).
    fn usable(&self) -> bool {
        self.success
            || (parse_version(&self.text).is_some() && !self.text.to_ascii_lowercase().contains("error"))
    }
}

/// Run `program args` without a console window, collecting stdout and stderr
/// through one pipe. `None` if it could not start or outlived [`PROBE_TIMEOUT`].
fn run(program: &Path, args: &[impl AsRef<OsStr>]) -> Option<Output> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let (reader, writer) = std::io::pipe().ok()?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(writer.try_clone().ok()?)
        .stderr(writer);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    // Close our copies of the write end so the reader sees end-of-file when
    // the tool exits.
    drop(command);

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.take(MAX_OUTPUT).read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    let bytes = receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok();

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if bytes.is_some() && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    Some(Output {
        success: status?.success(),
        text: String::from_utf8_lossy(&bytes?).into_owned(),
    })
}

/// The version in a tool's `--version` output: the first line that has one,
/// preferring the number after the word "version", ignoring anything in
/// parentheses (commit hashes, distro build tags, URLs).
pub(crate) fn parse_version(output: &str) -> Option<String> {
    output.lines().find_map(version_in_line).map(str::to_owned)
}

fn version_in_line(line: &str) -> Option<&str> {
    // Error lines quote toolchain names such as `1.99.1-x86_64-pc-windows-msvc`.
    let lead = line.trim_start().as_bytes();
    if lead.len() >= 5 && lead[..5].eq_ignore_ascii_case(b"error") {
        return None;
    }
    let mut depth = 0usize;
    let mut first = None;
    let mut after_keyword = false;
    for word in line.split_whitespace() {
        let in_parens = depth > 0 || word.starts_with('(');
        depth = (depth + word.matches('(').count()).saturating_sub(word.matches(')').count());
        if in_parens {
            continue;
        }
        if word.trim_end_matches(':').eq_ignore_ascii_case("version") {
            after_keyword = true;
            continue;
        }
        if let Some(version) = version_token(word) {
            if after_keyword {
                return Some(version);
            }
            first.get_or_insert(version);
        }
    }
    first
}

/// `word` as a version (`1.2`, `1.2.3`, `1.93.0-nightly`, `go1.25.3`,
/// `v0.20.0`), without its prefix and any trailing punctuation.
fn version_token(word: &str) -> Option<&str> {
    let word = word.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '\'' | '"' | '`'));
    let word = word
        .strip_prefix("go")
        .or_else(|| word.strip_prefix(['v', 'V']))
        .unwrap_or(word);
    let bytes = word.as_bytes();
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };

    // The numeric core: digits, then at least one `.digits`.
    let mut end = digits(0);
    if end == 0 {
        return None;
    }
    let mut dots = 0;
    while end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
        end += 1 + digits(end + 1);
        dots += 1;
    }
    if dots == 0 {
        return None;
    }
    // A pre-release suffix such as `-nightly`, `-beta.3` or `-stable`.
    if end + 1 < bytes.len() && bytes[end] == b'-' && bytes[end + 1].is_ascii_alphanumeric() {
        let suffix = bytes[end + 1..]
            .iter()
            .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'.')
            .count();
        end += 1 + suffix;
        while bytes[end - 1] == b'.' {
            end -= 1;
        }
    }
    Some(&word[..end])
}

/// The module version in `go version -m <binary>` output (the `mod` line).
fn parse_go_module_version(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next()? != "mod" {
            return None;
        }
        let _module = fields.next()?;
        version_token(fields.next()?).map(str::to_owned)
    })
}

/// A language's compiler or runtime that winget installs (Settings ›
/// Editor › Languages; the old first run's language installs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Package {
    /// What the button says: "Install LLVM".
    pub name: &'static str,
    /// winget's id.
    pub id: &'static str,
}

impl Package {
    /// winget's arguments that install it.
    pub fn winget_args(self) -> Vec<String> {
        ["install", "-e", "--accept-package-agreements", "--accept-source-agreements", "--id", self.id].map(str::to_owned).to_vec()
    }
}

const LLVM: Package = Package { name: "LLVM", id: "LLVM.LLVM" };
const RUST: Package = Package { name: "Rust", id: "Rustlang.Rustup" };
const GO: Package = Package { name: "Go", id: "GoLang.Go" };
const PYTHON: Package = Package { name: "Python", id: "Python.Python.3.13" };
const NODE: Package = Package { name: "Node.js", id: "OpenJS.NodeJS.LTS" };

/// The package that brings `language`'s compiler (a language id of the
/// servers' registry).
pub fn language_package(language: &str) -> Option<Package> {
    match language {
        "c" => Some(LLVM),
        "rust" => Some(RUST),
        "go" => Some(GO),
        "python" => Some(PYTHON),
        _ => None,
    }
}

/// The package of a runtime a language server needs.
pub fn runtime_package(toolchain: dove_lsp::registry::Toolchain) -> Package {
    use dove_lsp::registry::Toolchain;
    match toolchain {
        Toolchain::Node => NODE,
        Toolchain::Go => GO,
        Toolchain::Python => PYTHON,
    }
}

/// Each language with a compiler package ([`language_package`]) and its
/// compiler as found ("clang 19.1.7", "stable 1.91.1 · rustup",
/// "Python 3.13.1"), `None` when there is none.
pub async fn compilers() -> Vec<(&'static str, Option<SharedString>)> {
    let python = smol::unblock(|| {
        ["python", "python3", "py"]
            .into_iter()
            .find_map(|program| probe_program(program, &["--version"]))
            .map(|(_, version)| SharedString::from(version.map_or_else(|| "Python".to_owned(), |version| format!("Python {version}"))))
    });
    let chains = detect().await;
    let compiler = |name: &str| chains.iter().find(|chain| chain.name == name && chain.detected()).and_then(|chain| chain.headline.clone());
    vec![("c", compiler("C / C++")), ("rust", compiler("Rust")), ("go", compiler("Go")), ("python", python.await)]
}

/// Run `program args` in a console window of its own titled `title` and
/// wait until it closes (winget shows its progress there; dove has no
/// console to share). `Ok(true)` when it exited with status 0; a failing
/// command keeps its window open until a key is pressed, so its error can
/// be read. Blocking: call it off the UI thread.
#[cfg(windows)]
pub fn run_in_console(title: &str, program: &Path, args: &[String]) -> Result<bool, String> {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn quote(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '"', '&', '|', '<', '>', '^']) {
            return arg.to_owned();
        }
        format!("\"{}\"", arg.replace('"', "\\\""))
    }

    // The program is always quoted: with `cmd /S` the quotes pair up, so
    // `||` and `&` below stay inside the outer cmd's quotes and reach the
    // inner one.
    let mut line = vec![format!("\"{}\"", program.to_string_lossy())];
    line.extend(args.iter().map(|arg| quote(arg)));
    let line = format!("{} || (pause & exit /b 1)", line.join(" "));
    let title = title.replace('"', "'");
    let status = Command::new("cmd.exe")
        .args(["/D", "/S", "/C"])
        .raw_arg(format!("\"start \"{title}\" /WAIT cmd.exe /D /S /C \"{line}\"\""))
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|error| format!("couldn't open a console: {error}"))?;
    Ok(status.success())
}

#[cfg(not(windows))]
pub fn run_in_console(_title: &str, _program: &Path, _args: &[String]) -> Result<bool, String> {
    Err("opening a console isn't supported on this platform".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn version(output: &str) -> Option<String> {
        parse_version(output)
    }

    #[test]
    fn clang() {
        let llvm_mingw = "clang version 22.1.8 (https://github.com/llvm/llvm-project.git ca7933e47d3a3451d81e72ac174dcb5aa28b59d1)\n\
            Target: x86_64-w64-windows-gnu\n\
            Thread model: posix\n\
            InstalledDir: C:/Users/me/llvm-mingw-20260616-ucrt-x86_64/bin\n";
        assert_eq!(version(llvm_mingw).as_deref(), Some("22.1.8"));

        let official = "clang version 19.1.7\nTarget: x86_64-pc-windows-msvc\nThread model: posix\nInstalledDir: C:\\Program Files\\LLVM\\bin\n";
        assert_eq!(version(official).as_deref(), Some("19.1.7"));

        let apple = "Apple clang version 15.0.0 (clang-1500.3.9.4)\nTarget: arm64-apple-darwin23.4.0\nThread model: posix\n";
        assert_eq!(version(apple).as_deref(), Some("15.0.0"));

        let ubuntu = "Ubuntu clang version 18.1.3 (1ubuntu1)\nTarget: x86_64-pc-linux-gnu\n";
        assert_eq!(version(ubuntu).as_deref(), Some("18.1.3"));
    }

    #[test]
    fn llvm_tools() {
        let clangd = "clangd version 22.1.8 (https://github.com/llvm/llvm-project.git ca7933e47d3a3451d81e72ac174dcb5aa28b59d1)\n\
            Features: windows\n\
            Platform: x86_64-w64-windows-gnu; target=x86_64-w64-mingw32\n";
        assert_eq!(version(clangd).as_deref(), Some("22.1.8"));

        let lldb_dap = "lldb-dap: LLVM (http://llvm.org/):\n  LLVM version 22.1.8\n  Optimized build.\n\
            liblldb: lldb version 22.1.8 (https://github.com/llvm/llvm-project.git revision ca7933e4)\n";
        assert_eq!(version(lldb_dap).as_deref(), Some("22.1.8"));
    }

    #[test]
    fn gcc_gdb_and_msvc() {
        let gcc = "gcc (Ubuntu 13.2.0-23ubuntu4) 13.2.0\nCopyright (C) 2023 Free Software Foundation, Inc.\n";
        assert_eq!(version(gcc).as_deref(), Some("13.2.0"));

        let msys = "gcc.exe (Rev3, Built by MSYS2 project) 13.2.0\n";
        assert_eq!(version(msys).as_deref(), Some("13.2.0"));

        let gdb = "GNU gdb (GDB) 14.2\nCopyright (C) 2023 Free Software Foundation, Inc.\n";
        assert_eq!(version(gdb).as_deref(), Some("14.2"));

        let cl = "Microsoft (R) C/C++ Optimizing Compiler Version 19.40.33811 for x64\n\
            Copyright (C) Microsoft Corporation.  All rights reserved.\n\n\
            usage: cl [ option... ] filename... [ /link linkoption... ]\n";
        assert_eq!(version(cl).as_deref(), Some("19.40.33811"));
    }

    #[test]
    fn go_tools() {
        assert_eq!(version("go version go1.26.5 windows/amd64\n").as_deref(), Some("1.26.5"));
        assert_eq!(version("go version go1.25.3 linux/amd64\n").as_deref(), Some("1.25.3"));

        let gopls = "golang.org/x/tools/gopls v0.20.0\n    golang.org/x/tools/gopls@v0.20.0 h1:abc=\n";
        assert_eq!(version(gopls).as_deref(), Some("0.20.0"));

        let dlv = "Delve Debugger\nVersion: 1.25.2\nBuild: $Id: 1fb54a4b5a3a4e2ec1ee2ac30c30e3c4a0b0e6f0 $\n";
        assert_eq!(version(dlv).as_deref(), Some("1.25.2"));

        let goimports = "C:\\Users\\me\\go\\bin\\goimports.exe: go1.25.3\n\
            \tpath\tgolang.org/x/tools/cmd/goimports\n\
            \tmod\tgolang.org/x/tools\tv0.38.0\th1:abc=\n\
            \tdep\tgolang.org/x/mod\tv0.29.0\th1:def=\n\
            \tbuild\t-buildmode=exe\n";
        assert_eq!(parse_go_module_version(goimports).as_deref(), Some("0.38.0"));
        assert_eq!(parse_go_module_version("goimports: go1.25.3\n\tmod\tgolang.org/x/tools\t(devel)\t\n"), None);
    }

    #[test]
    fn rust_tools() {
        assert_eq!(version("rustc 1.99.1 (58cf8f9c3 2026-10-13)\n").as_deref(), Some("1.99.1"));
        assert_eq!(
            version("rustc 1.93.0-nightly (1d60f9e07 2025-11-01)\n").as_deref(),
            Some("1.93.0-nightly")
        );
        assert_eq!(version("rustc 1.92.0-beta.3 (a1b2c3d4e 2025-11-02)\n").as_deref(), Some("1.92.0-beta.3"));
        assert_eq!(version("cargo 1.99.1 (5f94df478 2026-08-27)\n").as_deref(), Some("1.99.1"));
        let rustup = "rustup 1.29.3 (edbc831ce 2026-11-02)\n\
            info: This is the version for the rustup toolchain manager, not the rustc compiler.\n\
            info: the currently active `rustc` version is `rustc 1.99.1 (58cf8f9c3 2026-10-13)`\n";
        assert_eq!(version(rustup).as_deref(), Some("1.29.3"));
        assert_eq!(
            version("rustfmt 1.10.0-stable (58cf8f9c35 2026-10-13)\n").as_deref(),
            Some("1.10.0-stable")
        );
        assert_eq!(
            version("rust-analyzer 0.3.2593-standalone\n").as_deref(),
            Some("0.3.2593-standalone")
        );
        // A rustup proxy whose component is missing prints no version.
        let missing = "error: Unknown binary 'rust-analyzer.exe' in official toolchain '1.99.1-x86_64-pc-windows-msvc'.\n";
        assert_eq!(version(missing), None);
    }

    #[test]
    fn cmake_and_ninja() {
        let cmake = "cmake version 4.4.3\n\nCMake suite maintained and supported by Kitware (kitware.com/cmake).\n";
        assert_eq!(version(cmake).as_deref(), Some("4.4.3"));
        assert_eq!(version("cmake version 3.31.6-msvc6\n").as_deref(), Some("3.31.6-msvc6"));
        assert_eq!(version("1.13.2\n").as_deref(), Some("1.13.2"));
        assert_eq!(version("1.11.1.git.kitware.jobserver-1\n").as_deref(), Some("1.11.1"));
    }

    #[test]
    fn not_versions() {
        assert_eq!(version(""), None);
        assert_eq!(version("usage: tool [flags]\n"), None);
        assert_eq!(version("built 2026-10-13 for x86_64\n"), None);
        assert_eq!(version_token("version"), None);
        assert_eq!(version_token("1.2."), Some("1.2"));
        assert_eq!(version_token("v1.2.3,"), Some("1.2.3"));
    }

    #[test]
    fn rust_channels() {
        assert_eq!(rust_channel("1.91.1"), ("stable", "1.91.1"));
        assert_eq!(rust_channel("1.92.0-beta.3"), ("beta", "1.92.0"));
        assert_eq!(rust_channel("1.93.0-nightly"), ("nightly", "1.93.0"));
    }

    #[test]
    fn headlines() {
        let tool = |name: &'static str, version: Option<&'static str>, found: bool| Tool {
            name: name.into(),
            version: version.map(SharedString::new_static),
            path: found.then(|| PathBuf::from(name)),
        };
        assert_eq!(
            headline(Headline::Compiler, &[tool("clang", Some("19.1.7"), true)]).as_deref(),
            Some("clang 19.1.7")
        );
        assert_eq!(headline(Headline::Compiler, &[tool("clang", None, false)]), None);
        assert_eq!(
            headline(
                Headline::Rust,
                &[tool("rustc", Some("1.99.1"), true), tool("rustup", Some("1.29.3"), true)]
            )
            .as_deref(),
            Some("stable 1.99.1 · rustup")
        );
        assert_eq!(
            headline(Headline::Rust, &[tool("rustc", Some("1.93.0-nightly"), true)]).as_deref(),
            Some("nightly 1.93.0")
        );
    }

    #[test]
    fn missing_compilers_install_with_winget() {
        assert_eq!(language_package("c").map(|package| package.name), Some("LLVM"));
        assert_eq!(language_package("rust").map(|package| package.id), Some("Rustlang.Rustup"));
        assert_eq!(language_package("markdown"), None);
        // gopls needs Go: the same package as Go's compiler, one install.
        assert_eq!(runtime_package(dove_lsp::registry::Toolchain::Go), language_package("go").unwrap());
        assert_eq!(GO.winget_args(), ["install", "-e", "--accept-package-agreements", "--accept-source-agreements", "--id", "GoLang.Go"]);
    }
}
