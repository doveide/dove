//! The debug adapters dove drives, which languages each debugs, and finding
//! them on this machine: on `PATH`, in the usual install folders, or in
//! dove's own adapters folder (where [`crate::install`] puts them).

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

/// A debug adapter dove knows how to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AdapterId {
    /// LLVM's own adapter (formerly `lldb-vscode`), shipped with LLVM.
    LldbDap,
    /// vadimcn's CodeLLDB, from its VS Code extension package.
    CodeLldb,
    /// Go's debugger, `dlv dap`.
    Delve,
    /// Microsoft's Python debugger.
    Debugpy,
    /// VS Code's JavaScript debugger, as its standalone DAP server.
    JsDebug,
    /// Samsung's .NET debugger.
    Netcoredbg,
}

impl AdapterId {
    pub const ALL: [AdapterId; 6] = [
        AdapterId::LldbDap,
        AdapterId::CodeLldb,
        AdapterId::Delve,
        AdapterId::Debugpy,
        AdapterId::JsDebug,
        AdapterId::Netcoredbg,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AdapterId::LldbDap => "lldb-dap",
            AdapterId::CodeLldb => "CodeLLDB",
            AdapterId::Delve => "Delve",
            AdapterId::Debugpy => "debugpy",
            AdapterId::JsDebug => "js-debug",
            AdapterId::Netcoredbg => "netcoredbg",
        }
    }

    /// The name in the debug pane's header.
    pub fn short(self) -> &'static str {
        match self {
            AdapterId::LldbDap => "lldb",
            AdapterId::CodeLldb => "codelldb",
            AdapterId::Delve => "dlv",
            AdapterId::Debugpy => "debugpy",
            AdapterId::JsDebug => "js-debug",
            AdapterId::Netcoredbg => "netcoredbg",
        }
    }

    /// The adapter for a VS Code `launch.json` configuration `type`.
    pub fn from_type(launch_json_type: &str) -> Option<Self> {
        Some(match launch_json_type {
            "lldb" => AdapterId::CodeLldb,
            "lldb-dap" | "cppdbg" | "cppvsdbg" => AdapterId::LldbDap,
            "go" => AdapterId::Delve,
            "python" | "debugpy" => AdapterId::Debugpy,
            "node" | "pwa-node" | "node-terminal" | "chrome" | "pwa-chrome" | "msedge" | "pwa-msedge" => AdapterId::JsDebug,
            "coreclr" | "netcoredbg" => AdapterId::Netcoredbg,
            _ => return None,
        })
    }

    /// What the debug pane calls the program's threads.
    pub fn thread_label(self) -> &'static str {
        match self {
            AdapterId::Delve => "Goroutines",
            _ => "Threads",
        }
    }

    /// Its folder under [`adapters_dir`], for the adapters dove installs.
    pub(crate) fn dir_name(self) -> &'static str {
        match self {
            AdapterId::LldbDap => "lldb-dap",
            AdapterId::CodeLldb => "codelldb",
            AdapterId::Delve => "delve",
            AdapterId::Debugpy => "debugpy",
            AdapterId::JsDebug => "js-debug",
            AdapterId::Netcoredbg => "netcoredbg",
        }
    }
}

/// A language dove can debug.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    C,
    Cpp,
    Rust,
    Zig,
    Swift,
    Go,
    Python,
    JavaScript,
    TypeScript,
    CSharp,
    FSharp,
    VisualBasic,
}

impl Language {
    /// The language of a source file, by its extension.
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match extension.as_str() {
            "c" | "h" => Language::C,
            "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "inl" | "m" | "mm" => Language::Cpp,
            "rs" => Language::Rust,
            "zig" => Language::Zig,
            "swift" => Language::Swift,
            "go" => Language::Go,
            "py" | "pyw" => Language::Python,
            "js" | "mjs" | "cjs" | "jsx" => Language::JavaScript,
            "ts" | "mts" | "cts" | "tsx" => Language::TypeScript,
            "cs" => Language::CSharp,
            "fs" | "fsx" | "fsi" => Language::FSharp,
            "vb" => Language::VisualBasic,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Language::C => "C",
            Language::Cpp => "C++",
            Language::Rust => "Rust",
            Language::Zig => "Zig",
            Language::Swift => "Swift",
            Language::Go => "Go",
            Language::Python => "Python",
            Language::JavaScript => "JavaScript",
            Language::TypeScript => "TypeScript",
            Language::CSharp => "C#",
            Language::FSharp => "F#",
            Language::VisualBasic => "Visual Basic",
        }
    }

    /// The adapters that debug it, the preferred first.
    pub fn adapters(self) -> &'static [AdapterId] {
        match self {
            Language::C | Language::Cpp | Language::Rust | Language::Zig | Language::Swift => {
                &[AdapterId::LldbDap, AdapterId::CodeLldb]
            }
            Language::Go => &[AdapterId::Delve],
            Language::Python => &[AdapterId::Debugpy],
            Language::JavaScript | Language::TypeScript => &[AdapterId::JsDebug],
            Language::CSharp | Language::FSharp | Language::VisualBasic => &[AdapterId::Netcoredbg],
        }
    }
}

/// How dove talks to a started adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connect {
    /// Over its stdin and stdout.
    Stdio,
    /// The adapter listens on TCP: the client replaces `{port}` in `args`
    /// with a free port and connects to 127.0.0.1.
    Tcp,
}

/// How to start an adapter found on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterCommand {
    pub id: AdapterId,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Set on top of dove's own environment.
    pub env: Vec<(String, String)>,
    pub connect: Connect,
}

/// Where dove installs adapters: `<local data>/dove/debug-adapters`.
pub fn adapters_dir() -> Option<PathBuf> {
    Some(dove_home::data_local_dir()?.join("dove").join("debug-adapters"))
}

/// Find adapter `id` on this machine (blocking: may run `python`, `go env`
/// or `xcrun` to ask).
pub fn find(id: AdapterId) -> Option<AdapterCommand> {
    find_in(id, &Env::current())
}

/// The first adapter for `language` found on this machine, in preference
/// order; else the first that can be installed (the first at all when none
/// can), for the UI to offer.
pub fn preferred(language: Language) -> Result<AdapterCommand, AdapterId> {
    let candidates = language.adapters();
    candidates.iter().find_map(|&id| find(id)).ok_or_else(|| {
        candidates
            .iter()
            .copied()
            .find(|&id| crate::install::installable(id))
            .unwrap_or(candidates[0])
    })
}

/// Where detection looks, and how it asks tools: the machine's own in
/// [`Env::current`], fake folders in tests.
pub(crate) struct Env<'a> {
    /// Folders to look for programs in, in order (`PATH`, then the usual
    /// install folders).
    pub dirs: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    pub adapters: Option<PathBuf>,
    /// `$GOBIN`.
    pub gobin: Option<PathBuf>,
    /// Run a program with arguments; its stdout when it succeeded.
    pub run: &'a dyn Fn(&Path, &[&str]) -> Option<String>,
}

impl Env<'static> {
    pub fn current() -> Self {
        let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        if cfg!(windows) {
            let program_files = std::env::var_os("ProgramFiles")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
            for folder in [r"LLVM\bin", r"Go\bin", r"nodejs", r"dotnet"] {
                dirs.push(program_files.join(folder));
            }
        } else {
            for folder in [
                "/opt/homebrew/opt/llvm/bin",
                "/usr/local/opt/llvm/bin",
                "/usr/local/go/bin",
                "/usr/local/bin",
                "/opt/homebrew/bin",
                "/usr/bin",
            ] {
                dirs.push(PathBuf::from(folder));
            }
        }
        dirs.retain(|dir| !dir.as_os_str().is_empty());
        Env {
            dirs,
            home: dove_home::home_dir(),
            adapters: adapters_dir(),
            gobin: std::env::var_os("GOBIN").map(PathBuf::from).filter(|dir| !dir.as_os_str().is_empty()),
            run: &run_tool,
        }
    }
}

impl Env<'_> {
    /// The first program `name` in [`Env::dirs`] (`.exe`, `.cmd` or `.bat`
    /// on Windows).
    pub fn which(&self, name: &str) -> Option<PathBuf> {
        self.dirs.iter().find_map(|dir| executable(dir, name))
    }
}

/// `dir/name` when it is a program (with an `.exe`, `.cmd` or `.bat`
/// extension on Windows).
fn executable(dir: &Path, name: &str) -> Option<PathBuf> {
    let extensions: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    extensions.iter().find_map(|extension| {
        let candidate = dir.join(format!("{name}{extension}"));
        candidate.is_file().then_some(candidate)
    })
}

/// Run `program` without a console window; its stdout when it succeeded.
pub(crate) fn run_tool(program: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    no_window(&mut command);
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Keep a child process from opening a console window on Windows.
pub(crate) fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

pub(crate) fn find_in(id: AdapterId, env: &Env) -> Option<AdapterCommand> {
    let command = |program: PathBuf, args: &[&str], connect: Connect| AdapterCommand {
        id,
        program,
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: Vec::new(),
        connect,
    };
    match id {
        AdapterId::LldbDap => find_lldb_dap(env).map(|program| command(program, &[], Connect::Stdio)),
        AdapterId::CodeLldb => {
            let name = if cfg!(windows) { "codelldb.exe" } else { "codelldb" };
            let program = env.adapters.as_ref()?.join("codelldb").join("extension").join("adapter").join(name);
            program
                .is_file()
                .then(|| command(program, &["--port", "{port}"], Connect::Tcp))
        }
        AdapterId::Delve => find_dlv(env).map(|program| command(program, &["dap", "--listen", "127.0.0.1:{port}"], Connect::Tcp)),
        AdapterId::Debugpy => find_debugpy(env),
        AdapterId::JsDebug => {
            let server = env
                .adapters
                .as_ref()?
                .join("js-debug")
                .join("js-debug")
                .join("src")
                .join("dapDebugServer.js");
            if !server.is_file() {
                return None;
            }
            let node = env.which("node")?;
            let server = server.to_string_lossy().into_owned();
            Some(command(node, &[&server, "{port}", "127.0.0.1"], Connect::Tcp))
        }
        AdapterId::Netcoredbg => env
            .which("netcoredbg")
            .or_else(|| {
                let name = if cfg!(windows) { "netcoredbg.exe" } else { "netcoredbg" };
                find_file(&env.adapters.as_ref()?.join("netcoredbg"), name, 3)
            })
            .map(|program| command(program, &["--interpreter=vscode"], Connect::Stdio)),
    }
}

fn find_lldb_dap(env: &Env) -> Option<PathBuf> {
    if let Some(found) = ["lldb-dap", "lldb-vscode"].iter().find_map(|name| env.which(name)) {
        return Some(found);
    }
    if cfg!(target_os = "macos")
        && let Some(path) = (env.run)(Path::new("xcrun"), &["-f", "lldb-dap"])
    {
        let path = PathBuf::from(path.trim());
        if path.is_file() {
            return Some(path);
        }
    }
    // Debian and Ubuntu name it after the LLVM version: `lldb-dap-19`.
    if cfg!(windows) {
        return None;
    }
    env.dirs.iter().find_map(|dir| {
        let entries = std::fs::read_dir(dir).ok()?;
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let version = ["lldb-dap-", "lldb-vscode-"]
                    .iter()
                    .find_map(|prefix| name.strip_prefix(prefix))?
                    .parse::<u32>()
                    .ok()?;
                entry.path().is_file().then(|| (version, entry.path()))
            })
            .max_by_key(|(version, _)| *version)
            .map(|(_, path)| path)
    })
}

fn find_dlv(env: &Env) -> Option<PathBuf> {
    if let Some(found) = env.which("dlv") {
        return Some(found);
    }
    if let Some(found) = env.gobin.as_deref().and_then(|dir| executable(dir, "dlv")) {
        return Some(found);
    }
    let gopath = env
        .which("go")
        .and_then(|go| (env.run)(&go, &["env", "GOPATH"]))
        .into_iter()
        .flat_map(|paths| {
            std::env::split_paths(paths.trim())
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join("bin"))
                .collect::<Vec<_>>()
        });
    let home = env.home.iter().map(|home| home.join("go").join("bin"));
    gopath.chain(home).find_map(|dir| executable(&dir, "dlv"))
}

/// A Python 3 that runs (not the Windows Store's placeholder), as the real
/// interpreter's path: `py -3`, `python3`, then `python`.
pub(crate) fn find_python(env: &Env) -> Option<PathBuf> {
    pythons(env).next()
}

fn pythons<'a>(env: &'a Env) -> impl Iterator<Item = PathBuf> + 'a {
    let launchers: &[(&str, &[&str])] = if cfg!(windows) {
        &[("py", &["-3"]), ("python3", &[]), ("python", &[])]
    } else {
        &[("python3", &[]), ("python", &[])]
    };
    launchers.iter().filter_map(|(name, pre)| {
        let program = env.which(name)?;
        let mut args = pre.to_vec();
        args.extend(["-c", "import sys; print(sys.executable) if sys.version_info[0] == 3 else sys.exit(1)"]);
        // The Store's `WindowsApps\python.exe` placeholder fails here unless
        // Python really is installed from the Store.
        let path = (env.run)(&program, &args)?;
        let path = PathBuf::from(path.trim());
        Some(if path.as_os_str().is_empty() { program } else { path })
    })
}

fn find_debugpy(env: &Env) -> Option<AdapterCommand> {
    let installed = env.adapters.as_ref().map(|dir| dir.join("debugpy")).filter(|dir| dir.join("debugpy").is_dir());
    for python in pythons(env) {
        let (env_vars, works) = if (env.run)(&python, &["-c", "import debugpy"]).is_some() {
            (Vec::new(), true)
        } else if let Some(dir) = &installed {
            (vec![("PYTHONPATH".to_owned(), dir.to_string_lossy().into_owned())], true)
        } else {
            (Vec::new(), false)
        };
        if works {
            return Some(AdapterCommand {
                id: AdapterId::Debugpy,
                program: python,
                args: vec!["-m".into(), "debugpy.adapter".into()],
                env: env_vars,
                connect: Connect::Stdio,
            });
        }
    }
    None
}

/// The first file `name` under `dir`, at most `depth` folders down.
fn find_file(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    subdirs.sort();
    subdirs.iter().find_map(|subdir| find_file(subdir, name, depth - 1))
}

/// Whether `line` is the adapter talking about itself rather than the
/// program: lldb-dap's banner and setup echo (it sends the program's own
/// output on the same `console` channel), and its warning that it has no
/// Rust plugin (dove reads the variables either way; nothing to act on).
pub fn is_chatter(line: &str) -> bool {
    line.starts_with("To get started with the debug console")
        || line.starts_with("For more information visit https://lldb.llvm.org")
        || (line.starts_with("Running ") && line.ends_with("Commands:"))
        || line.starts_with("(lldb) ")
        || line.starts_with("Executable binary set to ")
        || line.starts_with("Attached to process ")
        || line.starts_with("warning: This version of LLDB has no plugin for the language")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn exe(name: &str) -> String {
        format!("{name}{}", std::env::consts::EXE_SUFFIX)
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"").unwrap();
    }

    #[test]
    fn lldb_talking_about_itself_is_told_apart() {
        for line in [
            "To get started with the debug console try \"<variable>\", \"<lldb-cmd>\" or \"help [<lldb-cmd>]\"",
            "Running initCommands:",
            "(lldb) settings set stop-disassembly-display no-source",
            "Executable binary set to 'C:\\x\\crash.exe' (x86_64-pc-windows-gnu).",
            "Attached to process 64476.",
            "warning: This version of LLDB has no plugin for the language \"rust\". Inspection of frame variables will be limited.",
        ] {
            assert!(is_chatter(line), "{line}");
        }
        assert!(!is_chatter("summing 4 nodes"));
        assert!(!is_chatter("Running tests"));
    }

    fn no_tools(_: &Path, _: &[&str]) -> Option<String> {
        None
    }

    fn env<'a>(root: &Path, run: &'a dyn Fn(&Path, &[&str]) -> Option<String>) -> Env<'a> {
        Env {
            dirs: vec![root.join("bin")],
            home: Some(root.join("home")),
            adapters: Some(root.join("adapters")),
            gobin: None,
            run,
        }
    }

    #[test]
    fn launch_json_types() {
        assert_eq!(AdapterId::from_type("lldb"), Some(AdapterId::CodeLldb));
        assert_eq!(AdapterId::from_type("cppvsdbg"), Some(AdapterId::LldbDap));
        assert_eq!(AdapterId::from_type("go"), Some(AdapterId::Delve));
        assert_eq!(AdapterId::from_type("pwa-chrome"), Some(AdapterId::JsDebug));
        assert_eq!(AdapterId::from_type("coreclr"), Some(AdapterId::Netcoredbg));
        assert_eq!(AdapterId::from_type("java"), None);
        assert_eq!(AdapterId::Delve.thread_label(), "Goroutines");
        assert_eq!(AdapterId::Debugpy.thread_label(), "Threads");
    }

    #[test]
    fn languages_by_extension() {
        assert_eq!(Language::from_path(Path::new("src/main.rs")), Some(Language::Rust));
        assert_eq!(Language::from_path(Path::new("a/b.CPP")), Some(Language::Cpp));
        assert_eq!(Language::from_path(Path::new("app.mjs")), Some(Language::JavaScript));
        assert_eq!(Language::from_path(Path::new("Program.fs")), Some(Language::FSharp));
        assert_eq!(Language::from_path(Path::new("README")), None);
        assert_eq!(Language::Zig.adapters(), &[AdapterId::LldbDap, AdapterId::CodeLldb]);
        assert_eq!(Language::TypeScript.adapters(), &[AdapterId::JsDebug]);
    }

    #[test]
    fn finds_programs_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path(), &no_tools);
        assert_eq!(find_in(AdapterId::LldbDap, &env), None);
        touch(&dir.path().join("bin").join(exe("lldb-vscode")));
        let found = find_in(AdapterId::LldbDap, &env).unwrap();
        assert_eq!(found.program, dir.path().join("bin").join(exe("lldb-vscode")));
        assert_eq!(found.connect, Connect::Stdio);
        touch(&dir.path().join("bin").join(exe("lldb-dap")));
        assert_eq!(find_in(AdapterId::LldbDap, &env).unwrap().program, dir.path().join("bin").join(exe("lldb-dap")));

        touch(&dir.path().join("bin").join(exe("netcoredbg")));
        let found = find_in(AdapterId::Netcoredbg, &env).unwrap();
        assert_eq!(found.args, ["--interpreter=vscode"]);
    }

    #[cfg(not(windows))]
    #[test]
    fn finds_versioned_lldb_dap() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path(), &no_tools);
        touch(&dir.path().join("bin").join("lldb-dap-17"));
        touch(&dir.path().join("bin").join("lldb-dap-19"));
        assert_eq!(find_in(AdapterId::LldbDap, &env).unwrap().program, dir.path().join("bin").join("lldb-dap-19"));
    }

    #[test]
    fn finds_dlv_in_go_folders() {
        let dir = tempfile::tempdir().unwrap();
        let gopath = dir.path().join("gopath");
        let gopath_text = gopath.to_string_lossy().into_owned();
        let run = move |program: &Path, args: &[&str]| {
            (program.file_stem().is_some_and(|stem| stem == "go") && args == ["env", "GOPATH"]).then(|| format!("{gopath_text}\n"))
        };
        let mut env = env(dir.path(), &run);
        assert_eq!(find_in(AdapterId::Delve, &env), None);

        touch(&dir.path().join("home").join("go").join("bin").join(exe("dlv")));
        assert_eq!(find_in(AdapterId::Delve, &env).unwrap().program, dir.path().join("home").join("go").join("bin").join(exe("dlv")));

        // `go env GOPATH` comes before ~/go.
        touch(&dir.path().join("bin").join(exe("go")));
        touch(&gopath.join("bin").join(exe("dlv")));
        assert_eq!(find_in(AdapterId::Delve, &env).unwrap().program, gopath.join("bin").join(exe("dlv")));

        env.gobin = Some(dir.path().join("gobin"));
        touch(&dir.path().join("gobin").join(exe("dlv")));
        let found = find_in(AdapterId::Delve, &env).unwrap();
        assert_eq!(found.program, dir.path().join("gobin").join(exe("dlv")));
        assert_eq!(found.args, ["dap", "--listen", "127.0.0.1:{port}"]);
        assert_eq!(found.connect, Connect::Tcp);
    }

    #[test]
    fn finds_installed_adapters() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path(), &no_tools);
        let adapters = dir.path().join("adapters");

        let codelldb = adapters.join("codelldb").join("extension").join("adapter").join(exe("codelldb"));
        touch(&codelldb);
        let found = find_in(AdapterId::CodeLldb, &env).unwrap();
        assert_eq!((found.program, found.args, found.connect), (codelldb, vec!["--port".to_owned(), "{port}".to_owned()], Connect::Tcp));

        let server = adapters.join("js-debug").join("js-debug").join("src").join("dapDebugServer.js");
        touch(&server);
        // js-debug needs node.
        assert_eq!(find_in(AdapterId::JsDebug, &env), None);
        touch(&dir.path().join("bin").join(exe("node")));
        let found = find_in(AdapterId::JsDebug, &env).unwrap();
        assert_eq!(found.program, dir.path().join("bin").join(exe("node")));
        assert_eq!(found.args, [server.to_string_lossy().as_ref(), "{port}", "127.0.0.1"]);

        let netcoredbg = adapters.join("netcoredbg").join("netcoredbg").join(exe("netcoredbg"));
        touch(&netcoredbg);
        assert_eq!(find_in(AdapterId::Netcoredbg, &env).unwrap().program, netcoredbg);
    }

    #[test]
    fn finds_debugpy() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("python").join(exe("python"));
        let real_text = real.to_string_lossy().into_owned();
        // A Python that runs but has no debugpy of its own.
        let run = move |_: &Path, args: &[&str]| match args.last() {
            Some(script) if script.contains("sys.executable") => Some(format!("{real_text}\r\n")),
            _ => None,
        };
        let env = env(dir.path(), &run);
        // No Python at all.
        assert_eq!(find_in(AdapterId::Debugpy, &env), None);

        touch(&dir.path().join("bin").join(exe("python")));
        assert_eq!(find_in(AdapterId::Debugpy, &env), None);

        let installed = dir.path().join("adapters").join("debugpy");
        fs::create_dir_all(installed.join("debugpy")).unwrap();
        let found = find_in(AdapterId::Debugpy, &env).unwrap();
        assert_eq!(found.program, real);
        assert_eq!(found.args, ["-m", "debugpy.adapter"]);
        assert_eq!(found.env, [("PYTHONPATH".to_owned(), installed.to_string_lossy().into_owned())]);

        // A Python with debugpy needs no PYTHONPATH.
        let run = |_: &Path, _: &[&str]| Some(String::new());
        let env = Env { run: &run, ..env };
        let found = find_in(AdapterId::Debugpy, &env).unwrap();
        assert_eq!(found.program, dir.path().join("bin").join(exe("python")));
        assert!(found.env.is_empty());
    }

    #[test]
    fn a_broken_python_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path(), &no_tools);
        touch(&dir.path().join("bin").join(exe("python")));
        assert_eq!(find_python(&env), None);
    }
}
