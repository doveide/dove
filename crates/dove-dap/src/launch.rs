//! Launch configurations: what to debug and how, derived from what the
//! project builds (dove-build's targets), from the open file, from a
//! process to attach to, or read from `.dove/launch.json` (else VS Code's
//! `.vscode/launch.json`), and turned into each adapter's `launch` or
//! `attach` request.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    adapter::{self, AdapterCommand, AdapterId, Language},
    install,
    process::{self, ProcessInfo},
};

/// Whether dove starts the program or attaches to a running one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestKind {
    Launch,
    Attach,
}

/// One way to start debugging.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchConfig {
    /// "api", "kestrel".
    pub name: String,
    pub adapter: AdapterId,
    pub request: RequestKind,
    /// The executable, Go package folder or script.
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub stop_on_entry: bool,
    /// The process to attach to.
    pub pid: Option<u32>,
    /// Delve's mode: "debug", "exec" or "test".
    pub mode: Option<String>,
    /// For the run pill: "go run ./cmd/api", "build/Debug/kestrel.exe",
    /// "python app.py".
    pub description: String,
    /// The other `launch.json` keys, merged over the derived arguments.
    pub extra: Map<String, Value>,
    /// Derived from a build target: dove builds it first.
    pub build_first: bool,
    /// The adapter is `lldb-vscode` (LLVM 17 and older), whose commands
    /// can't start with `?` ([`LaunchConfig::adapter`] `LldbDap`).
    pub lldb_vscode: bool,
}

impl LaunchConfig {
    fn new(name: String, adapter: AdapterId, request: RequestKind) -> Self {
        LaunchConfig {
            name,
            adapter,
            request,
            program: None,
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            stop_on_entry: false,
            pid: None,
            mode: None,
            description: String::new(),
            extra: Map::new(),
            build_first: false,
            lldb_vscode: false,
        }
    }

    /// The body of the `launch` or `attach` request, in the shape
    /// [`LaunchConfig::adapter`] takes, with [`LaunchConfig::extra`] merged
    /// over it.
    pub fn arguments(&self) -> Value {
        let mut map = Map::new();
        let mut set = |key: &str, value: Value| {
            map.insert(key.to_owned(), value);
        };
        let env_object = || Value::Object(self.env.iter().map(|(key, value)| (key.clone(), Value::String(value.clone()))).collect());
        match self.request {
            RequestKind::Launch => {
                if self.adapter == AdapterId::JsDebug {
                    set("type", json!("pwa-node"));
                }
                if self.adapter == AdapterId::Delve {
                    set("mode", json!(self.mode.as_deref().unwrap_or("debug")));
                }
                if let Some(program) = &self.program {
                    set("program", json!(program.to_string_lossy()));
                }
                set("args", json!(self.args));
                if let Some(cwd) = &self.cwd {
                    set("cwd", json!(cwd.to_string_lossy()));
                }
                match self.adapter {
                    AdapterId::LldbDap => set(
                        "env",
                        Value::Array(self.env.iter().map(|(key, value)| json!(format!("{key}={value}"))).collect()),
                    ),
                    _ => set("env", env_object()),
                }
                match self.adapter {
                    AdapterId::Netcoredbg => set("stopAtEntry", json!(self.stop_on_entry)),
                    _ => set("stopOnEntry", json!(self.stop_on_entry)),
                }
                match self.adapter {
                    AdapterId::CodeLldb => set("terminal", json!("console")),
                    AdapterId::Debugpy => {
                        set("console", json!("internalConsole"));
                        set("justMyCode", json!(true));
                    }
                    AdapterId::JsDebug => set("console", json!("internalConsole")),
                    _ => {}
                }
            }
            RequestKind::Attach => match self.adapter {
                AdapterId::LldbDap | AdapterId::CodeLldb => {
                    if let Some(pid) = self.pid {
                        set("pid", json!(pid));
                    }
                }
                AdapterId::Delve => {
                    set("mode", json!("local"));
                    if let Some(pid) = self.pid {
                        set("processId", json!(pid));
                    }
                }
                AdapterId::Debugpy | AdapterId::Netcoredbg => {
                    if let Some(pid) = self.pid {
                        set("processId", json!(pid));
                    }
                }
                AdapterId::JsDebug => {
                    set("type", json!("pwa-node"));
                    if let Some(pid) = self.pid {
                        set("processId", json!(pid.to_string()));
                    }
                }
            },
        }
        for (key, value) in &self.extra {
            map.insert(key.clone(), value.clone());
        }
        if self.adapter == AdapterId::LldbDap {
            // Frames whose source is not on this computer (a runtime built
            // elsewhere) come as their disassembly too, not as a path to a
            // file that isn't there; the launch.json's own commands follow.
            let setting = if self.lldb_vscode { &LLDB_DISASSEMBLY_SETTING[1..] } else { LLDB_DISASSEMBLY_SETTING };
            let mut commands = vec![json!(setting)];
            match map.remove("initCommands") {
                Some(Value::Array(own)) => commands.extend(own),
                Some(own) => commands.push(own),
                None => {}
            }
            map.insert("initCommands".to_owned(), Value::Array(commands));
        }
        Value::Object(map)
    }
}

/// lldb shows the disassembly of a frame whose source file is missing, as
/// of one without debug information (its default, `no-debuginfo`, opens a
/// path that isn't there). The `?` keeps lldb-dap from echoing it into the
/// debug console unless it fails; `lldb-vscode`, before LLVM 18, has no `?`.
const LLDB_DISASSEMBLY_SETTING: &str = "?settings set stop-disassembly-display no-source";

/// Whether the adapter at `program` is `lldb-vscode` (`lldb-vscode-15`,
/// `lldb-vscode.exe`): LLVM renamed it `lldb-dap` in version 18.
pub fn is_lldb_vscode(program: &Path) -> bool {
    program.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("lldb-vscode"))
}

/// Debug the target `selection` picks in `project`: a go package under
/// Delve, else the executable cargo or CMake builds, under the preferred
/// native adapter (the one to install when none is found). Blocking: it
/// looks for adapters.
pub fn from_target(
    project: &dove_build::Project,
    options: &dove_build::RunOptions,
    selection: &dove_build::Selection,
) -> Result<LaunchConfig, String> {
    let mut config = target_config(project, options, selection)?;
    if config.adapter != AdapterId::Delve {
        let language = match project.system {
            dove_build::System::Cargo => Language::Rust,
            _ => Language::Cpp,
        };
        config.adapter = match adapter::preferred(language) {
            Ok(command) => command.id,
            Err(id) => id,
        };
    }
    Ok(config)
}

/// [`from_target`] without looking for adapters: a native program gets
/// lldb-dap (dove falls back to CodeLLDB when only that is installed). For
/// a configuration to write into `launch.json` ([`entry_text`]).
pub fn target_config(
    project: &dove_build::Project,
    options: &dove_build::RunOptions,
    selection: &dove_build::Selection,
) -> Result<LaunchConfig, String> {
    let target = options
        .target(selection)
        .ok_or_else(|| format!("{} builds no executable to debug", options.name))?;
    if let Some(package) = target.go_package() {
        return Ok(go_target(&project.root, &target.name, package));
    }
    let run = options.run_command(project, selection)?;
    Ok(native_target(&project.root, &target.name, run, AdapterId::LldbDap))
}

/// `config` as a `launch.json` configuration, indented as an item of
/// `"configurations"`, with the paths in `root` written from
/// `${workspaceFolder}`.
pub fn entry_text(config: &LaunchConfig, root: &Path) -> String {
    let quote = |text: &str| Value::String(text.to_owned()).to_string();
    let path = |path: &Path| match path.strip_prefix(root) {
        Ok(rest) if rest.as_os_str().is_empty() => "${workspaceFolder}".to_owned(),
        Ok(_) => format!("${{workspaceFolder}}/{}", relative(root, path)),
        Err(_) => path.to_string_lossy().into_owned(),
    };
    let request = match config.request {
        RequestKind::Launch => "launch",
        RequestKind::Attach => "attach",
    };
    let mut fields = vec![("name", quote(&config.name)), ("type", quote(launch_type(config.adapter))), ("request", quote(request))];
    if let Some(program) = &config.program {
        fields.push(("program", quote(&path(program))));
    }
    if let Some(mode) = &config.mode {
        fields.push(("mode", quote(mode)));
    }
    fields.push(("args", json!(config.args).to_string()));
    if let Some(cwd) = &config.cwd {
        fields.push(("cwd", quote(&path(cwd))));
    }
    let body: Vec<String> = fields.iter().map(|(key, value)| format!("            \"{key}\": {value}")).collect();
    format!("        {{\n{}\n        }}", body.join(",\n"))
}

/// The `launch.json` `type` that reads back as `adapter`.
fn launch_type(adapter: AdapterId) -> &'static str {
    match adapter {
        AdapterId::LldbDap => "lldb-dap",
        AdapterId::CodeLldb => "lldb",
        AdapterId::Delve => "go",
        AdapterId::Debugpy => "debugpy",
        AdapterId::JsDebug => "pwa-node",
        AdapterId::Netcoredbg => "coreclr",
    }
}

/// `text` (a `launch.json`, comments and all) with `entry` added as the
/// last of its `"configurations"`, and the line (from 0) `entry` starts
/// on. `None` when it has no such list.
pub fn add_entry(text: &str, entry: &str) -> Option<(String, usize)> {
    let (close, last) = configurations_end(text)?;
    // On a line of its own after what the list has (and the comments
    // after that), a comma after the last configuration when it has none.
    let after = text[..close].trim_end().len();
    let mut out = String::with_capacity(text.len() + entry.len() + 8);
    match last {
        Some(end) if !text[..end].ends_with(',') => {
            out.push_str(&text[..end]);
            out.push(',');
            out.push_str(&text[end..after]);
        }
        _ => out.push_str(&text[..after]),
    }
    out.push('\n');
    let line = out.matches('\n').count();
    out.push_str(entry);
    if !text[after..close].contains('\n') {
        // `[]` on one line: the `]` goes on the next.
        out.push_str("\n    ");
    }
    out.push_str(&text[after..]);
    Some((out, line))
}

/// Where the `]` closing the top level's `"configurations"` list is in
/// `text`, and the end of the last thing in the list (`None` when it is
/// empty). Strings and comments are skipped.
fn configurations_end(text: &str) -> Option<(usize, Option<usize>)> {
    let mut chars = text.char_indices().peekable();
    let mut depth = 0usize;
    let mut key = String::new();
    let mut wants_list = false;
    let mut list = None;
    let mut last = None;
    while let Some((at, c)) = chars.next() {
        match c {
            '/' if chars.peek().is_some_and(|(_, next)| *next == '/') => {
                for (_, skipped) in chars.by_ref() {
                    if skipped == '\n' {
                        break;
                    }
                }
                continue;
            }
            '/' if chars.peek().is_some_and(|(_, next)| *next == '*') => {
                chars.next();
                let mut previous = '\0';
                for (_, skipped) in chars.by_ref() {
                    if previous == '*' && skipped == '/' {
                        break;
                    }
                    previous = skipped;
                }
                continue;
            }
            c if c.is_whitespace() => continue,
            '"' => {
                let mut string = String::new();
                let mut end = text.len();
                while let Some((quote_at, inside)) = chars.next() {
                    match inside {
                        '\\' => {
                            chars.next();
                        }
                        '"' => {
                            end = quote_at + 1;
                            break;
                        }
                        _ => string.push(inside),
                    }
                }
                wants_list = false;
                if list.is_some() {
                    last = Some(end);
                } else if depth == 1 {
                    key = string;
                }
                continue;
            }
            ':' => {
                wants_list = list.is_none() && depth == 1 && key == "configurations";
                continue;
            }
            '[' if wants_list => {
                depth += 1;
                list = Some(depth);
                wants_list = false;
                continue;
            }
            '[' | '{' => depth += 1,
            ']' if list == Some(depth) => return Some((at, last)),
            ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        wants_list = false;
        if list.is_some() {
            last = Some(at + c.len_utf8());
        }
    }
    None
}

fn go_target(root: &Path, name: &str, package: &str) -> LaunchConfig {
    let mut config = LaunchConfig::new(name.to_owned(), AdapterId::Delve, RequestKind::Launch);
    let relative = package.trim_start_matches("./");
    config.program = Some(if relative.is_empty() || relative == "." {
        root.to_path_buf()
    } else {
        root.join(relative)
    });
    config.cwd = Some(root.to_path_buf());
    config.mode = Some("debug".to_owned());
    config.description = format!("go run {package}");
    config
}

fn native_target(root: &Path, name: &str, run: dove_build::RunCommand, adapter: AdapterId) -> LaunchConfig {
    let mut config = LaunchConfig::new(name.to_owned(), adapter, RequestKind::Launch);
    config.description = relative(root, &run.program);
    config.program = Some(run.program);
    config.args = run.args;
    config.cwd = Some(run.cwd);
    config.build_first = true;
    config
}

/// Debug the open file: a Python, JavaScript or TypeScript script, or the
/// Go package a `.go` file belongs to. `None` for other files.
pub fn for_file(path: &Path, root: &Path) -> Option<LaunchConfig> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let (adapter, program, mode) = match Language::from_path(path)? {
        Language::Python => (AdapterId::Debugpy, path.to_path_buf(), None),
        Language::JavaScript | Language::TypeScript => (AdapterId::JsDebug, path.to_path_buf(), None),
        Language::Go => (AdapterId::Delve, path.parent()?.to_path_buf(), Some("debug".to_owned())),
        _ => return None,
    };
    let mut config = LaunchConfig::new(name, adapter, RequestKind::Launch);
    config.description = describe(adapter, RequestKind::Launch, Some(&program), None, mode.as_deref(), root, &Map::new());
    config.program = Some(program);
    config.cwd = Some(root.to_path_buf());
    config.mode = mode;
    Some(config)
}

/// Attach to `process` with the adapter for its runtime (for native
/// processes, the preferred native adapter, or the one to install).
pub fn attach(process: &ProcessInfo) -> LaunchConfig {
    let language = process::language_of(process);
    let adapter = match language.adapters() {
        [only] => *only,
        _ => match adapter::preferred(language) {
            Ok(command) => command.id,
            Err(id) => id,
        },
    };
    let mut config = LaunchConfig::new(process.name.clone(), adapter, RequestKind::Attach);
    config.pid = Some(process.pid);
    config.description = format!("attach to {} ({})", process.name, process.pid);
    config
}

/// Debug `program` with `args` in `cwd`: a Python, JavaScript or
/// TypeScript script, a Go package (its folder or a `.go` file in it), else
/// a native executable under the preferred native adapter.
pub fn for_program(program: &Path, args: Vec<String>, cwd: &Path) -> LaunchConfig {
    let name = program.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let mut config = if program.is_dir() {
        let mut config = go_target(cwd, &name, ".");
        config.program = Some(program.to_path_buf());
        config
    } else if let Some(config) = for_file(program, cwd) {
        config
    } else {
        let adapter = match adapter::preferred(Language::Cpp) {
            Ok(command) => command.id,
            Err(id) => id,
        };
        let mut config = LaunchConfig::new(name, adapter, RequestKind::Launch);
        config.description = relative(cwd, program);
        config.program = Some(program.to_path_buf());
        config
    };
    config.args = args;
    config.cwd = Some(cwd.to_path_buf());
    config
}

/// The adapter for `config`, or the one to install. A native program whose
/// preferred adapter (lldb-dap) is missing uses CodeLLDB when that is there.
/// Blocking: it looks for adapters.
pub fn find_adapter(config: &mut LaunchConfig) -> Result<AdapterCommand, AdapterId> {
    if let Some(command) = adapter::find(config.adapter) {
        return Ok(command);
    }
    let alternatives: &[AdapterId] = match config.adapter {
        AdapterId::LldbDap => &[AdapterId::CodeLldb],
        AdapterId::CodeLldb => &[AdapterId::LldbDap],
        _ => &[],
    };
    for &other in alternatives {
        if let Some(command) = adapter::find(other) {
            config.adapter = other;
            return Ok(command);
        }
    }
    if install::installable(config.adapter) {
        return Err(config.adapter);
    }
    Err(alternatives
        .iter()
        .copied()
        .find(|&other| install::installable(other))
        .inspect(|&other| {
            config.adapter = other;
        })
        .unwrap_or(config.adapter))
}

/// The configurations in `.dove/launch.json`, else `.vscode/launch.json`
/// (none when neither exists). Comments and trailing commas are allowed,
/// VS Code's variables are substituted (`${file}` is `active_file`), and
/// configurations of debuggers dove doesn't drive are skipped; it's an
/// error only when none could be used.
pub fn load_file(root: &Path, active_file: Option<&Path>) -> Result<Vec<LaunchConfig>, String> {
    let Some(path) = [".dove", ".vscode"]
        .iter()
        .map(|dir| root.join(dir).join("launch.json"))
        .find(|path| path.is_file())
    else {
        return Ok(Vec::new());
    };
    let text = std::fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let vars = Vars {
        root,
        file: active_file,
        home: dove_home::home_dir(),
        env: &env_var,
    };
    parse(&text, &vars).map_err(|err| format!("{}: {err}", path.display()))
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// What `${…}` variables stand for.
struct Vars<'a> {
    root: &'a Path,
    file: Option<&'a Path>,
    home: Option<PathBuf>,
    env: &'a dyn Fn(&str) -> Option<String>,
}

impl Vars<'_> {
    fn value(&self, name: &str) -> Option<String> {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        Some(match name {
            "workspaceFolder" | "workspaceRoot" | "cwd" => text(self.root),
            "workspaceFolderBasename" => self.root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
            "userHome" => text(self.home.as_deref()?),
            "pathSeparator" | "/" => std::path::MAIN_SEPARATOR.to_string(),
            "file" => text(self.file?),
            "fileDirname" => text(self.file?.parent()?),
            "fileBasename" => self.file?.file_name()?.to_string_lossy().into_owned(),
            "fileBasenameNoExtension" => self.file?.file_stem()?.to_string_lossy().into_owned(),
            "fileExtname" => format!(".{}", self.file?.extension()?.to_string_lossy()),
            "relativeFile" => text(self.file?.strip_prefix(self.root).ok()?),
            _ => {
                let variable = name.strip_prefix("env:")?;
                (self.env)(variable).unwrap_or_default()
            }
        })
    }

    /// `text` with every known `${…}` replaced; unknown ones are kept.
    fn substitute(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            match after.find('}') {
                Some(end) => {
                    match self.value(&after[..end]) {
                        Some(value) => out.push_str(&value),
                        None => out.push_str(&rest[start..start + 2 + end + 1]),
                    }
                    rest = &after[end + 1..];
                }
                None => {
                    out.push_str(&rest[start..]);
                    rest = "";
                }
            }
        }
        out.push_str(rest);
        out
    }

    fn substitute_all(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.substitute(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.substitute_all(item)),
            Value::Object(map) => map.values_mut().for_each(|item| self.substitute_all(item)),
            _ => {}
        }
    }
}

/// Keys VS Code handles itself, or that dove reads into [`LaunchConfig`]'s
/// fields; the rest go to the adapter.
const HANDLED_KEYS: &[&str] = &[
    "name",
    "type",
    "request",
    "program",
    "args",
    "cwd",
    "env",
    "environment",
    "stopOnEntry",
    "stopAtEntry",
    "processId",
    "pid",
    "mode",
    "preLaunchTask",
    "postDebugTask",
    "presentation",
    "internalConsoleOptions",
    "serverReadyAction",
    "debugServer",
    "externalConsole",
    "windows",
    "osx",
    "linux",
];

fn parse(text: &str, vars: &Vars) -> Result<Vec<LaunchConfig>, String> {
    let json: Value = serde_json::from_str(&strip_jsonc(text)).map_err(|err| err.to_string())?;
    let entries = json
        .get("configurations")
        .and_then(Value::as_array)
        .ok_or_else(|| "no \"configurations\" list".to_owned())?;
    let mut configs = Vec::new();
    let mut skipped = Vec::new();
    for entry in entries {
        match config_from_json(entry, vars) {
            Ok(config) => configs.push(config),
            Err(reason) => skipped.push(reason),
        }
    }
    if configs.is_empty() && !skipped.is_empty() {
        return Err(skipped.join("; "));
    }
    Ok(configs)
}

fn config_from_json(entry: &Value, vars: &Vars) -> Result<LaunchConfig, String> {
    let Value::Object(object) = entry else {
        return Err("a configuration isn't an object".to_owned());
    };
    let mut object = object.clone();
    // The current platform's overrides.
    let platform = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "osx",
        _ => "linux",
    };
    if let Some(Value::Object(overrides)) = object.get(platform).cloned() {
        object.extend(overrides);
    }
    let mut value = Value::Object(object);
    vars.substitute_all(&mut value);
    let Value::Object(object) = value else { unreachable!() };

    let string = |key: &str| object.get(key).and_then(Value::as_str);
    let name = string("name").unwrap_or("Unnamed").to_owned();
    let kind = string("type").ok_or_else(|| format!("{name}: no \"type\""))?;
    let adapter = AdapterId::from_type(kind).ok_or_else(|| format!("{name}: dove has no debugger for type \"{kind}\""))?;
    let request = match string("request").unwrap_or("launch") {
        "launch" => RequestKind::Launch,
        "attach" => RequestKind::Attach,
        other => return Err(format!("{name}: unknown request \"{other}\"")),
    };
    let mut config = LaunchConfig::new(name, adapter, request);
    let path = |key: &str| {
        string(key).filter(|text| !text.is_empty()).map(|text| {
            let path = PathBuf::from(text);
            if path.is_relative() { vars.root.join(path) } else { path }
        })
    };
    config.program = path("program");
    config.cwd = path("cwd").or_else(|| (request == RequestKind::Launch).then(|| vars.root.to_path_buf()));
    config.args = match object.get("args") {
        Some(Value::Array(items)) => items.iter().map(text_of).collect(),
        Some(Value::String(line)) => line.split_whitespace().map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    if let Some(Value::Object(env)) = object.get("env") {
        for (key, value) in env {
            if !value.is_null() {
                config.env.insert(key.clone(), text_of(value));
            }
        }
    }
    // cppdbg's `[{ "name": …, "value": … }]`.
    if let Some(Value::Array(env)) = object.get("environment") {
        for item in env {
            if let (Some(key), Some(value)) = (item.get("name").and_then(Value::as_str), item.get("value")) {
                config.env.insert(key.to_owned(), text_of(value));
            }
        }
    }
    config.stop_on_entry = ["stopOnEntry", "stopAtEntry"]
        .iter()
        .any(|key| object.get(*key).and_then(Value::as_bool) == Some(true));
    // `${command:pickProcess}` and the like leave it to the attach picker.
    config.pid = ["processId", "pid"].iter().find_map(|key| match object.get(*key)? {
        Value::Number(number) => number.as_u64().and_then(|pid| u32::try_from(pid).ok()),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    });
    config.mode = string("mode").map(str::to_owned);
    config.extra = object
        .iter()
        .filter(|(key, _)| !HANDLED_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    // js-debug tells browsers from node by its own type names.
    if adapter == AdapterId::JsDebug {
        match kind {
            "chrome" | "pwa-chrome" => config.extra.insert("type".into(), json!("pwa-chrome")),
            "msedge" | "pwa-msedge" => config.extra.insert("type".into(), json!("pwa-msedge")),
            _ => None,
        };
    }
    config.description = describe(
        adapter,
        request,
        config.program.as_deref(),
        config.pid,
        config.mode.as_deref(),
        vars.root,
        &config.extra,
    );
    Ok(config)
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The run pill's text for a configuration.
fn describe(
    adapter: AdapterId,
    request: RequestKind,
    program: Option<&Path>,
    pid: Option<u32>,
    mode: Option<&str>,
    root: &Path,
    extra: &Map<String, Value>,
) -> String {
    if request == RequestKind::Attach {
        return match pid {
            Some(pid) => format!("attach to {pid}"),
            None => "attach".to_owned(),
        };
    }
    if adapter == AdapterId::Debugpy
        && let Some(module) = extra.get("module").and_then(Value::as_str)
    {
        return format!("python -m {module}");
    }
    let Some(program) = program else {
        return adapter.label().to_owned();
    };
    let shown = relative(root, program);
    match adapter {
        AdapterId::Debugpy => format!("python {shown}"),
        AdapterId::JsDebug => format!("node {shown}"),
        AdapterId::Delve => {
            let package = if shown.is_empty() || shown == "." {
                ".".to_owned()
            } else if Path::new(&shown).is_absolute() || shown.starts_with("./") {
                shown
            } else {
                format!("./{shown}")
            };
            match mode {
                Some("test") => format!("go test {package}"),
                Some("exec") => relative(root, program),
                _ => format!("go run {package}"),
            }
        }
        _ => shown,
    }
}

/// `path` relative to `root` with `/` separators when it is inside it, else
/// `path` as it is.
fn relative(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rest) => rest
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// JSON with comments and trailing commas made plain JSON.
fn strip_jsonc(text: &str) -> String {
    // Comments first, keeping strings intact.
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            plain.push(c);
            match c {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        plain.push(escaped);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                plain.push(c);
            }
            ('/', Some('/')) => {
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        plain.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = '\0';
                for skipped in chars.by_ref() {
                    if previous == '*' && skipped == '/' {
                        break;
                    }
                    if skipped == '\n' {
                        plain.push('\n');
                    }
                    previous = skipped;
                }
                plain.push(' ');
            }
            _ => plain.push(c),
        }
    }
    // Then commas before a closing bracket.
    let mut out = String::with_capacity(plain.len());
    let mut in_string = false;
    let mut escaped = false;
    for (at, c) in plain.char_indices() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else if c == '"' {
            in_string = true;
        } else if c == ',' && matches!(plain[at + 1..].trim_start().chars().next(), Some('}' | ']')) {
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env(name: &str) -> Option<String> {
        (name == "API_TOKEN").then(|| "s3cret".to_owned())
    }

    fn vars<'a>(root: &'a Path, file: Option<&'a Path>) -> Vars<'a> {
        Vars {
            root,
            file,
            home: Some(PathBuf::from("/home/ana")),
            env: &test_env,
        }
    }

    fn config(adapter: AdapterId, request: RequestKind) -> LaunchConfig {
        let mut config = LaunchConfig::new("app".into(), adapter, request);
        config.program = Some(PathBuf::from("/src/app"));
        config.args = vec!["--port".into(), "8000".into()];
        config.cwd = Some(PathBuf::from("/src"));
        config.env.insert("RUST_LOG".into(), "debug".into());
        config.pid = Some(4242);
        config
    }

    #[test]
    fn strips_comments_and_trailing_commas() {
        let text = r#"{
            // a comment
            "a": "http://x//y", /* block
            comment */ "b": [1, 2,],
            "c": {"d": "a,}", "e": "q\"//",},
        }"#;
        let value: Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(value, json!({"a": "http://x//y", "b": [1, 2], "c": {"d": "a,}", "e": "q\"//"}}));
    }

    #[test]
    fn substitutes_variables() {
        let root = Path::new("/work/shop");
        let file = root.join("api").join("main.py");
        let vars = vars(root, Some(&file));
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(vars.substitute("${workspaceFolder}/x"), format!("{}/x", root.display()));
        assert_eq!(vars.substitute("${workspaceFolderBasename}"), "shop");
        assert_eq!(vars.substitute("${file}"), file.to_string_lossy());
        assert_eq!(vars.substitute("${fileDirname}"), root.join("api").to_string_lossy());
        assert_eq!(vars.substitute("${fileBasenameNoExtension}${fileExtname}"), "main.py");
        assert_eq!(vars.substitute("token=${env:API_TOKEN};${env:MISSING}."), "token=s3cret;.");
        assert_eq!(vars.substitute("${userHome}"), Path::new("/home/ana").to_string_lossy());
        assert_eq!(vars.substitute("${relativeFile}"), format!("api{sep}main.py"));
        assert_eq!(vars.substitute("${command:pickProcess} ${unclosed"), "${command:pickProcess} ${unclosed");

        let no_file = Vars { file: None, ..vars };
        assert_eq!(no_file.substitute("${file}"), "${file}");
    }

    #[test]
    fn parses_launch_json() {
        let root = Path::new("/work/shop");
        let text = r#"{
          "version": "0.2.0",
          "configurations": [
            {
              // The API server.
              "name": "api",
              "type": "go",
              "request": "launch",
              "mode": "debug",
              "program": "${workspaceFolder}/cmd/api",
              "args": ["-addr", ":8080",],
              "env": {"TOKEN": "${env:API_TOKEN}", "PORT": 8080, "UNSET": null},
              "preLaunchTask": "build",
              "showLog": true,
            },
            {"name": "script", "type": "python", "program": "tools/seed.py", "justMyCode": false, "stopOnEntry": true},
            {"name": "web", "type": "chrome", "request": "launch", "url": "http://localhost:3000"},
            {"name": "native", "type": "cppdbg", "request": "launch", "program": "${workspaceFolder}/build/app",
             "environment": [{"name": "A", "value": "1"}], "stopAtEntry": true, "MIMode": "gdb"},
            {"name": "attach", "type": "coreclr", "request": "attach", "processId": "${command:pickProcess}"},
            {"name": "pid", "type": "lldb", "request": "attach", "pid": "1234"},
            {"name": "java", "type": "java", "request": "launch"},
          ],
          /* compounds are ignored */
          "compounds": [],
        }"#;
        let configs = parse(text, &vars(root, None)).unwrap();
        let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
        assert_eq!(names, ["api", "script", "web", "native", "attach", "pid"]);

        let api = &configs[0];
        assert_eq!(api.adapter, AdapterId::Delve);
        assert_eq!(api.request, RequestKind::Launch);
        assert_eq!(api.program, Some(PathBuf::from(format!("{}/cmd/api", root.display()))));
        assert_eq!(api.args, ["-addr", ":8080"]);
        assert_eq!(api.cwd.as_deref(), Some(root));
        assert_eq!(api.env.get("TOKEN").map(String::as_str), Some("s3cret"));
        assert_eq!(api.env.get("PORT").map(String::as_str), Some("8080"));
        assert!(!api.env.contains_key("UNSET"));
        assert_eq!(api.mode.as_deref(), Some("debug"));
        assert_eq!(api.description, "go run ./cmd/api");
        assert_eq!(api.extra, json!({"showLog": true}).as_object().unwrap().clone());

        let script = &configs[1];
        assert_eq!(script.adapter, AdapterId::Debugpy);
        assert_eq!(script.program, Some(root.join("tools/seed.py")));
        assert!(script.stop_on_entry);
        assert_eq!(script.description, "python tools/seed.py");
        // launch.json's own keys win over the derived ones.
        assert_eq!(script.arguments()["justMyCode"], json!(false));

        let web = &configs[2];
        assert_eq!(web.adapter, AdapterId::JsDebug);
        assert_eq!(web.arguments()["type"], json!("pwa-chrome"));
        assert_eq!(web.arguments()["url"], json!("http://localhost:3000"));

        let native = &configs[3];
        assert_eq!(native.adapter, AdapterId::LldbDap);
        assert!(native.stop_on_entry);
        assert_eq!(native.env.get("A").map(String::as_str), Some("1"));
        assert_eq!(native.description, "build/app");
        assert!(!native.extra.contains_key("environment"));

        let attach = &configs[4];
        assert_eq!((attach.adapter, attach.request, attach.pid), (AdapterId::Netcoredbg, RequestKind::Attach, None));
        assert_eq!(attach.cwd, None);
        assert_eq!(configs[5].pid, Some(1234));
        assert_eq!(configs[5].adapter, AdapterId::CodeLldb);
    }

    #[test]
    fn unknown_types_fail_only_when_nothing_loads() {
        let vars = vars(Path::new("/w"), None);
        let err = parse(r#"{"configurations": [{"name": "j", "type": "java"}, {"name": "x"}]}"#, &vars).unwrap_err();
        assert!(err.contains("j: dove has no debugger for type \"java\""), "{err}");
        assert!(err.contains("x: no \"type\""), "{err}");
        assert_eq!(parse(r#"{"configurations": []}"#, &vars).unwrap(), Vec::new());
        assert!(parse("{", &vars).is_err());
    }

    #[test]
    fn loads_dove_before_vscode() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_file(dir.path(), None).unwrap(), Vec::new());
        std::fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        std::fs::write(
            dir.path().join(".vscode").join("launch.json"),
            r#"{"configurations": [{"name": "vscode", "type": "node", "program": "${file}"}]}"#,
        )
        .unwrap();
        let file = dir.path().join("index.js");
        let configs = load_file(dir.path(), Some(&file)).unwrap();
        assert_eq!(configs[0].name, "vscode");
        assert_eq!(configs[0].program.as_deref(), Some(file.as_path()));
        assert_eq!(configs[0].description, "node index.js");

        std::fs::create_dir_all(dir.path().join(".dove")).unwrap();
        std::fs::write(
            dir.path().join(".dove").join("launch.json"),
            r#"{"configurations": [{"name": "dove", "type": "lldb-dap", "program": "app",}]}"#,
        )
        .unwrap();
        let configs = load_file(dir.path(), None).unwrap();
        assert_eq!(configs[0].name, "dove");
        assert_eq!(configs[0].program, Some(dir.path().join("app")));
    }

    #[test]
    fn launch_arguments_per_adapter() {
        let launch = |adapter| config(adapter, RequestKind::Launch).arguments();
        let common = json!({"program": "/src/app", "args": ["--port", "8000"], "cwd": "/src"});
        let with = |extra: Value| {
            let mut value = common.clone();
            value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            value
        };
        let lldb = json!({"initCommands": [LLDB_DISASSEMBLY_SETTING]});
        assert_eq!(
            launch(AdapterId::LldbDap),
            with(json!({"env": ["RUST_LOG=debug"], "stopOnEntry": false, "initCommands": [LLDB_DISASSEMBLY_SETTING]}))
        );
        assert_eq!(
            launch(AdapterId::CodeLldb),
            with(json!({"env": {"RUST_LOG": "debug"}, "stopOnEntry": false, "terminal": "console"}))
        );
        assert_eq!(
            launch(AdapterId::Delve),
            with(json!({"mode": "debug", "env": {"RUST_LOG": "debug"}, "stopOnEntry": false}))
        );
        assert_eq!(
            launch(AdapterId::Debugpy),
            with(json!({"env": {"RUST_LOG": "debug"}, "stopOnEntry": false, "console": "internalConsole", "justMyCode": true}))
        );
        assert_eq!(
            launch(AdapterId::JsDebug),
            with(json!({"type": "pwa-node", "env": {"RUST_LOG": "debug"}, "stopOnEntry": false, "console": "internalConsole"}))
        );
        assert_eq!(launch(AdapterId::Netcoredbg), with(json!({"env": {"RUST_LOG": "debug"}, "stopAtEntry": false})));

        let mut test = config(AdapterId::Delve, RequestKind::Launch);
        test.mode = Some("test".into());
        test.extra.insert("buildFlags".into(), json!("-tags=integration"));
        let arguments = test.arguments();
        assert_eq!(arguments["mode"], json!("test"));
        assert_eq!(arguments["buildFlags"], json!("-tags=integration"));
        // A launch.json's own lldb commands run after dove's.
        let mut own = config(AdapterId::LldbDap, RequestKind::Launch);
        own.extra.insert("initCommands".into(), json!(["command source ~/.lldbinit-app"]));
        assert_eq!(
            own.arguments()["initCommands"],
            json!([LLDB_DISASSEMBLY_SETTING, "command source ~/.lldbinit-app"])
        );
        assert_eq!(config(AdapterId::LldbDap, RequestKind::Attach).arguments()["initCommands"], lldb["initCommands"]);
    }

    #[test]
    fn attach_arguments_per_adapter() {
        let attach = |adapter| config(adapter, RequestKind::Attach).arguments();
        assert_eq!(attach(AdapterId::LldbDap), json!({"pid": 4242, "initCommands": [LLDB_DISASSEMBLY_SETTING]}));
        assert_eq!(attach(AdapterId::CodeLldb), json!({"pid": 4242}));
        assert_eq!(attach(AdapterId::Delve), json!({"mode": "local", "processId": 4242}));
        assert_eq!(attach(AdapterId::Debugpy), json!({"processId": 4242}));
        assert_eq!(attach(AdapterId::JsDebug), json!({"type": "pwa-node", "processId": "4242"}));
        assert_eq!(attach(AdapterId::Netcoredbg), json!({"processId": 4242}));
    }

    #[test]
    fn derives_go_and_native_targets() {
        let root = Path::new("/work/shop");
        let api = go_target(root, "api", "./cmd/api");
        assert_eq!(api.adapter, AdapterId::Delve);
        assert_eq!(api.program, Some(root.join("cmd/api")));
        assert_eq!(api.mode.as_deref(), Some("debug"));
        assert_eq!(api.description, "go run ./cmd/api");
        assert!(!api.build_first);
        assert_eq!(go_target(root, "shop", ".").program.as_deref(), Some(root));

        let run = dove_build::RunCommand {
            program: root.join("build").join("Debug").join("kestrel.exe"),
            args: vec!["--verbose".into()],
            cwd: root.to_path_buf(),
        };
        let kestrel = native_target(root, "kestrel", run, AdapterId::CodeLldb);
        assert_eq!(kestrel.adapter, AdapterId::CodeLldb);
        assert_eq!(kestrel.description, "build/Debug/kestrel.exe");
        assert_eq!(kestrel.args, ["--verbose"]);
        assert!(kestrel.build_first);
    }

    #[test]
    fn derives_a_cargo_target() {
        if dove_os::paths::find_program("cargo").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"hello\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("main.rs"), "fn main() {}\n").unwrap();
        let project = dove_build::detect(dir.path()).unwrap();
        let options = project.run_options();
        let config = from_target(&project, &options, &dove_build::Selection::default()).unwrap();
        assert_eq!(config.name, "hello");
        assert!(Language::Rust.adapters().contains(&config.adapter));
        let program = config.program.unwrap();
        assert!(program.ends_with(format!("debug/hello{}", std::env::consts::EXE_SUFFIX)), "{}", program.display());
        assert!(config.build_first);
    }

    #[test]
    fn derives_a_go_target() {
        if dove_os::paths::find_program("go").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("go.mod"), "module example.com/shop\n\ngo 1.21\n").unwrap();
        let api = dir.path().join("cmd").join("api");
        std::fs::create_dir_all(&api).unwrap();
        std::fs::write(api.join("main.go"), "package main\n\nfunc main() {}\n").unwrap();
        let project = dove_build::detect(dir.path()).unwrap();
        let options = project.run_options();
        let selection = dove_build::Selection {
            target: Some("api".into()),
            config: None,
        };
        let config = from_target(&project, &options, &selection).unwrap();
        assert_eq!(config.adapter, AdapterId::Delve);
        assert_eq!(config.description, "go run ./cmd/api");
        assert_eq!(config.program, Some(dir.path().join("cmd/api")));
        assert!(!config.build_first);
    }

    #[test]
    fn debugs_the_open_file() {
        let root = Path::new("/work/shop");
        let script = for_file(&root.join("app.py"), root).unwrap();
        assert_eq!((script.adapter, script.description.as_str()), (AdapterId::Debugpy, "python app.py"));
        let module = for_file(&root.join("web").join("server.mjs"), root).unwrap();
        assert_eq!((module.adapter, module.description.as_str()), (AdapterId::JsDebug, "node web/server.mjs"));
        let ts = for_file(&root.join("index.ts"), root).unwrap();
        assert_eq!(ts.adapter, AdapterId::JsDebug);
        let go = for_file(&root.join("cmd").join("api").join("main.go"), root).unwrap();
        assert_eq!(go.adapter, AdapterId::Delve);
        assert_eq!(go.program, Some(root.join("cmd").join("api")));
        assert_eq!(go.description, "go run ./cmd/api");
        assert_eq!(for_file(&root.join("main.go"), root).unwrap().description, "go run .");
        assert_eq!(for_file(&root.join("main.rs"), root), None);
    }

    #[test]
    fn attaches_by_runtime() {
        let process = ProcessInfo {
            pid: 77,
            name: "python3.12".into(),
            exe: None,
            command: "python3.12 app.py".into(),
            memory: 0,
        };
        let config = attach(&process);
        assert_eq!((config.adapter, config.request, config.pid), (AdapterId::Debugpy, RequestKind::Attach, Some(77)));
        assert_eq!(config.description, "attach to python3.12 (77)");
    }

    #[test]
    fn a_written_configuration_reads_back_the_same() {
        let root = Path::new("/work/shop");
        let mut config = LaunchConfig::new("shop \"main\"".into(), AdapterId::LldbDap, RequestKind::Launch);
        config.program = Some(root.join("target").join("debug").join("shop.exe"));
        config.args = vec!["--port".into(), "8000".into()];
        config.cwd = Some(root.to_path_buf());
        let text = format!("{{\n    \"configurations\": [\n{}\n    ]\n}}\n", entry_text(&config, root));
        assert!(text.contains("\"program\": \"${workspaceFolder}/target/debug/shop.exe\""), "{text}");
        let read = parse(&text, &vars(root, None)).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!((&read[0].name, read[0].adapter, read[0].request), (&config.name, config.adapter, config.request));
        assert_eq!((&read[0].program, &read[0].args, &read[0].cwd), (&config.program, &config.args, &config.cwd));
        for adapter in AdapterId::ALL {
            assert_eq!(AdapterId::from_type(launch_type(adapter)), Some(adapter));
        }
    }

    #[test]
    fn a_configuration_is_added_after_the_others() {
        let root = Path::new("/work/shop");
        let entry = |name: &str| {
            let mut config = LaunchConfig::new(name.into(), AdapterId::LldbDap, RequestKind::Launch);
            config.program = Some(root.join("app"));
            entry_text(&config, root)
        };
        let names = |text: &str| parse(text, &vars(root, None)).unwrap().into_iter().map(|config| config.name).collect::<Vec<_>>();
        // A comment after the last one: the comma goes after the
        // configuration, not into the comment.
        let text = format!("{{\n    // F5 debugs the first.\n    \"configurations\": [\n{}\n        // more to come\n    ]\n}}\n", entry("one"));
        let (added, line) = add_entry(&text, &entry("two")).unwrap();
        assert_eq!(names(&added), ["one", "two"]);
        assert_eq!(added.lines().nth(line + 1), Some("            \"name\": \"two\","));
        // A trailing comma already there.
        let trailing = format!("{{\"configurations\": [\n{},\n    ]}}", entry("one"));
        assert_eq!(names(&add_entry(&trailing, &entry("two")).unwrap().0), ["one", "two"]);
        // An empty list, after the word in a string and in a comment.
        let empty = "{\n    \"note\": \"\\\"configurations\\\": [\",\n    // \"configurations\": [\n    \"configurations\": []\n}\n";
        assert_eq!(names(&add_entry(empty, &entry("one")).unwrap().0), ["one"]);
        assert_eq!(add_entry("{}", &entry("one")), None);
    }

    #[test]
    fn lldb_vscode_gets_its_commands_without_the_question_mark() {
        let mut old = config(AdapterId::LldbDap, RequestKind::Launch);
        old.lldb_vscode = true;
        assert_eq!(old.arguments()["initCommands"], json!(["settings set stop-disassembly-display no-source"]));
        assert!(is_lldb_vscode(Path::new("/usr/bin/lldb-vscode-15")));
        assert!(!is_lldb_vscode(Path::new("/usr/bin/lldb-dap")));
    }
}
