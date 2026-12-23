//! The language servers dove knows, as data: `servers.toml` (beside this
//! crate's `Cargo.toml`) lists each language's files and servers, and each
//! server's program, arguments, settings and install recipe. It is parsed
//! once, on first use, and checked: every server a language names exists,
//! every download is pinned to a SHA-256, every install path stays inside
//! its folder.

use std::{collections::BTreeMap, path::Path, sync::LazyLock};

use serde::Deserialize;
use serde_json::Value;

/// The registry dove ships.
const SERVERS_TOML: &str = include_str!("../servers.toml");

/// Every language and server dove knows.
#[derive(Debug)]
pub struct Registry {
    pub languages: Vec<Language>,
    pub servers: Vec<Server>,
    /// Node.js, which the npm-installed servers run on.
    pub node: Runtime,
}

/// The registry dove ships, parsed on first use. The tests parse the same
/// text, so a broken registry fails them first.
static REGISTRY: LazyLock<Registry> = LazyLock::new(|| Registry::parse(SERVERS_TOML).unwrap_or_else(|err| panic!("servers.toml: {err}")));

pub fn registry() -> &'static Registry {
    &REGISTRY
}

/// This machine as the registry's download tables name platforms:
/// `windows-x86_64`, `linux-aarch64`, `macos-aarch64`.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The platform whose builds `platform` runs under emulation, for a server
/// with no build of its own there: Windows 11 on Arm runs x64 programs.
pub fn emulated(platform: &str) -> Option<&'static str> {
    (platform == "windows-aarch64").then_some("windows-x86_64")
}

/// A language some server covers.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Language {
    pub id: String,
    pub name: String,
    /// File-name globs.
    pub files: Vec<String>,
    /// (glob, `languageId`): the first glob that matches names the document's
    /// language for the server.
    #[serde(default)]
    pub document_ids: Vec<(String, String)>,
    /// Server ids, preferred first.
    pub servers: Vec<String>,
    /// Its share of the problems store: `lsp:<id>`.
    #[serde(skip)]
    pub origin: String,
}

impl Language {
    /// Whether the language covers the file called `name`.
    pub fn covers(&self, name: &str) -> bool {
        self.files.iter().any(|glob| glob_match(glob, name))
    }

    /// The `languageId` `didOpen` gives the server for the file called `name`.
    pub fn document_id(&self, name: &str) -> &str {
        self.document_ids.iter().find(|(glob, _)| glob_match(glob, name)).map_or(self.id.as_str(), |(_, id)| id.as_str())
    }
}

/// A language server.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub id: String,
    /// The program looked up on PATH and in the usual install folders.
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// How it prints its version; `None` when it can't.
    #[serde(default)]
    pub version_args: Option<Vec<String>>,
    /// Files that mark a project root, for files outside the open project.
    #[serde(default)]
    pub root_markers: Vec<String>,
    /// Pass the folder of the build's `compile_commands.json`, else of the
    /// one [`crate::compile_db`] makes (clangd).
    #[serde(default)]
    pub compile_commands: bool,
    #[serde(default)]
    pub initialization_options: Option<Value>,
    /// The workspace configuration, by section (`json`, `yaml`, …).
    #[serde(default)]
    pub settings: Option<Value>,
    #[serde(default)]
    pub install: Option<Install>,
}

impl Server {
    /// The folder under dove's servers folder its installs go to: servers
    /// from one npm package share it.
    pub fn install_dir_name(&self) -> Option<&str> {
        Some(match self.install.as_ref()? {
            Install::Npm { package, .. } => package.rsplit('/').next().unwrap_or(package),
            _ => &self.id,
        })
    }

    /// The version dove installs.
    pub fn pinned_version(&self) -> Option<&str> {
        self.install.as_ref().map(Install::version)
    }

    /// Its workspace configuration, with each `dove:<name>` URL pointing at
    /// dove's own schema, written under `servers` (`schemas/<name>.json`).
    pub fn workspace_settings(&self, servers: Option<&Path>) -> Option<Value> {
        let mut settings = self.settings.clone()?;
        let dir = servers.map_or_else(std::env::temp_dir, Path::to_path_buf).join("schemas");
        visit_dove_urls(&mut settings, &mut |name| {
            let provided = PROVIDED
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .find(|(known, _)| known == name)
                .map(|(_, text)| text.clone());
            let text = match provided {
                Some(text) => text,
                None => SCHEMAS.iter().find(|(known, _)| *known == name)?.1.to_string(),
            };
            let path = dir.join(format!("{name}.json"));
            if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
                let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, text));
                if let Err(err) = written {
                    log::warn!("could not write {}: {err}", path.display());
                    return None;
                }
            }
            Some(crate::path_to_uri(&path).as_str().to_owned())
        });
        Some(settings)
    }
}

/// How dove installs a server into its own folder.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Install {
    /// An npm package, run on Node.js: `bin` is its entry script inside the
    /// package, `integrity` the registry's hash of the package, checked
    /// against what npm installed.
    Npm {
        package: String,
        version: String,
        integrity: String,
        bin: String,
        /// More packages (`name@version`) installed beside it.
        #[serde(default)]
        with: Vec<String>,
    },
    /// A release file per platform, pinned by its SHA-256.
    Download { version: String, download: BTreeMap<String, Asset> },
    /// `go install package@version`.
    Go { package: String, version: String },
    /// `pip install package==version` into a virtual environment, run as
    /// `python -m module`.
    Pip { package: String, version: String, module: String },
}

impl Install {
    pub fn version(&self) -> &str {
        match self {
            Install::Npm { version, .. }
            | Install::Download { version, .. }
            | Install::Go { version, .. }
            | Install::Pip { version, .. } => version,
        }
    }

    /// What it runs on, which must be there first.
    pub fn toolchain(&self) -> Option<Toolchain> {
        match self {
            Install::Npm { .. } => Some(Toolchain::Node),
            Install::Go { .. } => Some(Toolchain::Go),
            Install::Pip { .. } => Some(Toolchain::Python),
            Install::Download { .. } => None,
        }
    }
}

/// What an install recipe needs on the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toolchain {
    /// dove can install it.
    Node,
    Go,
    Python,
}

impl Toolchain {
    pub fn name(self) -> &'static str {
        match self {
            Toolchain::Node => "Node.js",
            Toolchain::Go => "Go",
            Toolchain::Python => "Python 3",
        }
    }

    /// Where to get it when dove can't install it.
    pub fn url(self) -> &'static str {
        match self {
            Toolchain::Node => "https://nodejs.org",
            Toolchain::Go => "https://go.dev/dl",
            Toolchain::Python => "https://www.python.org/downloads",
        }
    }
}

/// One downloadable file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub url: String,
    /// Lower-case hex.
    pub sha256: String,
    /// The program inside: a path in the archive, or the name to save a
    /// plain (or gzipped) file as.
    pub bin: String,
}

/// A runtime dove can install for servers that need one.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub name: String,
    pub command: String,
    pub version: String,
    /// One on PATH older than this is passed over.
    #[serde(default)]
    pub min_version: Option<String>,
    pub download: BTreeMap<String, Asset>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    runtime: Runtimes,
    language: Vec<Language>,
    server: Vec<Server>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Runtimes {
    node: Runtime,
}

/// dove's own JSON schemas, by name, for `dove:<name>` URLs in settings.
const SCHEMAS: &[(&str, &str)] = &[("launch", include_str!("../schemas/launch.json"))];

/// Schemas the app makes while it runs (`dove:settings`, from its settings
/// registry), by name; they win over [`SCHEMAS`].
static PROVIDED: std::sync::RwLock<Vec<(String, String)>> = std::sync::RwLock::new(Vec::new());

/// The schemas the app provides while it runs ([`provide_schema`]): their
/// `dove:<name>` URLs are known though no file of them is built in.
const RUNTIME_SCHEMAS: &[&str] = &["settings", "project-settings", "theme", "keymap", "tasks"];

/// Serve `text` as the schema of `dove:<name>` URLs in servers' settings.
pub fn provide_schema(name: &str, text: String) {
    let mut provided = PROVIDED.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    provided.retain(|(known, _)| known != name);
    provided.push((name.to_string(), text));
}

/// Call `replace` with the name of every `dove:<name>` string in `value`,
/// putting what it returns in its place.
fn visit_dove_urls(value: &mut Value, replace: &mut dyn FnMut(&str) -> Option<String>) {
    match value {
        Value::String(text) => {
            if let Some(url) = text.strip_prefix("dove:").and_then(&mut *replace) {
                *text = url;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| visit_dove_urls(item, replace)),
        Value::Object(map) => map.values_mut().for_each(|item| visit_dove_urls(item, replace)),
        _ => {}
    }
}

impl Registry {
    /// Parse and check a registry.
    pub fn parse(text: &str) -> Result<Registry, String> {
        let file: File = toml::from_str(text).map_err(|err| err.to_string())?;
        let registry = Registry {
            languages: file.language.into_iter().map(|language| Language { origin: format!("lsp:{}", language.id), ..language }).collect(),
            servers: file.server,
            node: file.runtime.node,
        };
        registry.check()?;
        Ok(registry)
    }

    fn check(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for language in &self.languages {
            if !seen.insert(("language", language.id.as_str())) {
                return Err(format!("language {} is listed twice", language.id));
            }
            if language.servers.is_empty() {
                return Err(format!("language {} has no server", language.id));
            }
            for server in &language.servers {
                if self.server(server).is_none() {
                    return Err(format!("language {} names server {server}, which isn't listed", language.id));
                }
            }
        }
        for server in &self.servers {
            if !seen.insert(("server", server.id.as_str())) {
                return Err(format!("server {} is listed twice", server.id));
            }
            match &server.install {
                Some(Install::Download { download, .. }) => check_assets(&server.id, download)?,
                Some(Install::Npm { integrity, bin, .. }) => {
                    if !integrity.starts_with("sha512-") {
                        return Err(format!("{}: the npm integrity must be a sha512 one", server.id));
                    }
                    check_relative(&server.id, bin)?;
                }
                _ => {}
            }
            if let Some(settings) = &server.settings {
                let mut unknown = None;
                visit_dove_urls(&mut settings.clone(), &mut |name| {
                    if !SCHEMAS.iter().any(|(known, _)| *known == name) && !RUNTIME_SCHEMAS.contains(&name) {
                        unknown = Some(name.to_owned());
                    }
                    None
                });
                if let Some(name) = unknown {
                    return Err(format!("{}: there's no schema dove:{name}", server.id));
                }
            }
        }
        // Servers sharing an install folder must agree on what goes in it.
        for server in &self.servers {
            for other in &self.servers {
                if server.install_dir_name() == other.install_dir_name()
                    && server.install_dir_name().is_some()
                    && server.pinned_version() != other.pinned_version()
                {
                    return Err(format!("{} and {} share an install but pin different versions", server.id, other.id));
                }
            }
        }
        check_assets(&self.node.name, &self.node.download)
    }

    pub fn language(&self, id: &str) -> Option<&Language> {
        self.languages.iter().find(|language| language.id == id)
    }

    pub fn server(&self, id: &str) -> Option<&Server> {
        self.servers.iter().find(|server| server.id == id)
    }

    /// The language covering `path`, by its file name.
    pub fn language_for_path(&self, path: &Path) -> Option<&Language> {
        let name = path.file_name()?.to_str()?;
        self.languages.iter().find(|language| language.covers(name))
    }

    /// The servers of `language`, preferred first.
    pub fn servers_of<'r>(&'r self, language: &'r Language) -> impl Iterator<Item = &'r Server> + 'r {
        language.servers.iter().filter_map(|id| self.server(id))
    }

    /// The languages `server` serves.
    pub fn languages_of<'r>(&'r self, server: &'r Server) -> impl Iterator<Item = &'r Language> + 'r {
        self.languages.iter().filter(|language| language.servers.contains(&server.id))
    }
}

fn check_assets(owner: &str, assets: &BTreeMap<String, Asset>) -> Result<(), String> {
    for (platform, asset) in assets {
        if !asset.url.starts_with("https://") {
            return Err(format!("{owner} ({platform}): downloads must be https"));
        }
        if asset.sha256.len() != 64 || !asset.sha256.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(format!("{owner} ({platform}): sha256 must be 64 lower-case hex digits"));
        }
        check_relative(owner, &asset.bin)?;
    }
    Ok(())
}

/// A path inside an install folder: relative, without `..` or drive syntax.
fn check_relative(owner: &str, path: &str) -> Result<(), String> {
    let bad = path.is_empty() || path.starts_with(['/', '\\']) || path.contains(':') || path.split(['/', '\\']).any(|part| part == "..");
    if bad {
        return Err(format!("{owner}: {path:?} must be a plain relative path"));
    }
    Ok(())
}

/// Whether file name `name` matches `glob`, where `*` stands for any run of
/// characters. Case is ignored.
pub fn glob_match(glob: &str, name: &str) -> bool {
    let glob = glob.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let mut parts = glob.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        // No `*`: the whole name.
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_registry_parses_and_resolves() {
        let registry = Registry::parse(SERVERS_TOML).unwrap();
        for id in [
            "c",
            "rust",
            "go",
            "typescript",
            "python",
            "json",
            "css",
            "html",
            "yaml",
            "toml",
            "markdown",
            "shell",
            "dockerfile",
            "cmake",
            "lua",
        ] {
            let language = registry.language(id).unwrap_or_else(|| panic!("{id} is missing"));
            assert!(registry.servers_of(language).count() == language.servers.len());
        }
        // The servers dove ran before the registry keep their names, programs
        // and arguments.
        let clangd = registry.server("clangd").unwrap();
        assert_eq!(
            clangd.args,
            [
                "--background-index",
                "--background-index-priority=low",
                "--pch-storage=disk",
                "--clang-tidy",
                "--header-insertion=never",
                "--log=error"
            ]
        );
        assert!(clangd.compile_commands);
        assert_eq!(registry.server("tsserver").unwrap().command, "typescript-language-server");
        let python: Vec<&str> = registry.servers_of(registry.language("python").unwrap()).map(|server| server.command.as_str()).collect();
        assert_eq!(python, ["pyright-langserver", "pylsp"]);
        // Every server can be installed somewhere, and every download is
        // there for Windows on x86-64 (and so on Arm, under emulation).
        for server in &registry.servers {
            let install = server.install.as_ref().unwrap_or_else(|| panic!("{} has no install", server.id));
            if let Install::Download { download, .. } = install {
                assert!(download.contains_key("windows-x86_64"), "{} has no Windows build", server.id);
            }
        }
        assert!(registry.node.download.contains_key("windows-x86_64"));
        // JSON, CSS and HTML share one package.
        let json = registry.server("vscode-json-language-server").unwrap();
        assert_eq!(json.install_dir_name(), Some("vscode-langservers-extracted"));
        assert_eq!(registry.server("vscode-css-language-server").unwrap().install_dir_name(), json.install_dir_name());
        assert_eq!(registry.languages_of(json).map(|language| language.id.as_str()).collect::<Vec<_>>(), ["json"]);
    }

    #[test]
    fn files_map_to_languages_and_document_ids() {
        let registry = registry();
        let language = |name: &str| registry.language_for_path(Path::new(name)).map(|language| language.id.as_str());
        let id = |name: &str| registry.language_for_path(Path::new(name)).unwrap().document_id(name).to_owned();
        assert_eq!(language("src/main.rs"), Some("rust"));
        assert_eq!(language("queue.H"), Some("c"));
        assert_eq!(id("queue.h"), "c");
        assert_eq!(id("queue.hpp"), "cpp");
        assert_eq!(id("App.tsx"), "typescriptreact");
        assert_eq!(id("App.jsx"), "javascriptreact");
        assert_eq!(id("index.mjs"), "javascript");
        assert_eq!(id("index.ts"), "typescript");
        assert_eq!(id("tsconfig.build.json"), "jsonc");
        assert_eq!(id("package.json"), "json");
        assert_eq!(id("theme.scss"), "scss");
        assert_eq!(id("deploy.sh"), "shellscript");
        assert_eq!(language("Dockerfile"), Some("dockerfile"));
        assert_eq!(language("Dockerfile.dev"), Some("dockerfile"));
        assert_eq!(language("CMakeLists.txt"), Some("cmake"));
        assert_eq!(language("Cargo.lock"), Some("toml"));
        assert_eq!(language("notes.txt"), None);
        assert_eq!(language("README"), None);
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(glob_match("*.rs", "MAIN.RS"));
        assert!(!glob_match("*.rs", "main.rsx"));
        assert!(glob_match("tsconfig*.json", "tsconfig.json"));
        assert!(glob_match("tsconfig*.json", "tsconfig.app.json"));
        assert!(!glob_match("tsconfig*.json", "jsconfig.json"));
        assert!(glob_match("Dockerfile", "dockerfile"));
        assert!(!glob_match("Dockerfile", "Dockerfile.dev"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*b*c", "a-b-c"));
        assert!(!glob_match("a*b*c", "a-c-b"));
        // The last part can't reuse what an earlier one matched.
        assert!(!glob_match("ab*b", "ab"));
    }

    #[test]
    fn json_settings_point_at_doves_schemas() {
        let dir = tempfile::tempdir().unwrap();
        let json = registry().server("vscode-json-language-server").unwrap();
        let settings = json.workspace_settings(Some(dir.path())).unwrap();
        let schemas = settings["json"]["schemas"].as_array().unwrap();
        let launch = schemas.iter().find(|schema| schema["fileMatch"][0] == ".dove/launch.json").unwrap();
        let written = dir.path().join("schemas").join("launch.json");
        assert_eq!(launch["url"], crate::path_to_uri(&written).as_str());
        let schema: Value = serde_json::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
        assert!(schema["definitions"]["configuration"]["properties"]["type"]["enum"].as_array().unwrap().contains(&"lldb".into()));
        assert!(schemas.iter().any(|schema| schema["fileMatch"][0] == "package.json"));
        assert_eq!(settings["json"]["validate"]["enable"], true);
    }

    #[test]
    fn the_bundled_registry_loads_with_the_settings_schema_the_app_provides() {
        // The static dove starts with: a panic here is dove dying at launch.
        let json = registry().server("vscode-json-language-server").unwrap();
        provide_schema("settings", r#"{"type":"object"}"#.to_owned());
        provide_schema("project-settings", r#"{"type":"object","title":"project"}"#.to_owned());
        provide_schema("keymap", r#"{"type":"array","title":"keymap"}"#.to_owned());
        provide_schema("tasks", r#"{"type":"array","title":"tasks"}"#.to_owned());
        let dir = tempfile::tempdir().unwrap();
        let settings = json.workspace_settings(Some(dir.path())).unwrap();
        let schemas = settings["json"]["schemas"].as_array().unwrap();
        let own = schemas.iter().find(|schema| schema["fileMatch"][0] == "dove/settings.jsonc").unwrap();
        let written = dir.path().join("schemas").join("settings.json");
        assert_eq!(own["url"], crate::path_to_uri(&written).as_str());
        assert_eq!(std::fs::read_to_string(&written).unwrap(), r#"{"type":"object"}"#);
        let proj = schemas.iter().find(|schema| schema["fileMatch"][0] == ".dove/settings.jsonc").unwrap();
        let proj_written = dir.path().join("schemas").join("project-settings.json");
        assert_eq!(proj["url"], crate::path_to_uri(&proj_written).as_str());
        let keymap = schemas.iter().find(|schema| schema["fileMatch"][0] == "dove/keymap.jsonc").unwrap();
        let keymap_written = dir.path().join("schemas").join("keymap.json");
        assert_eq!(keymap["url"], crate::path_to_uri(&keymap_written).as_str());
        assert_eq!(std::fs::read_to_string(&keymap_written).unwrap(), r#"{"type":"array","title":"keymap"}"#);
        let tasks = schemas.iter().find(|schema| schema["fileMatch"][0] == "dove/tasks.jsonc").unwrap();
        let tasks_written = dir.path().join("schemas").join("tasks.json");
        assert_eq!(tasks["url"], crate::path_to_uri(&tasks_written).as_str());
        assert_eq!(std::fs::read_to_string(&tasks_written).unwrap(), r#"{"type":"array","title":"tasks"}"#);
    }

    #[test]
    fn broken_registries_are_refused() {
        let base = |language: &str, server: &str| {
            format!(
                "[runtime.node]\nname = \"Node.js\"\ncommand = \"node\"\nversion = \"1\"\n[runtime.node.download.windows-x86_64]\n\
                 url = \"https://example.com/node.zip\"\nsha256 = \"{}\"\nbin = \"node.exe\"\n{language}\n{server}",
                "0".repeat(64)
            )
        };
        let language = "[[language]]\nid = \"x\"\nname = \"X\"\nfiles = [\"*.x\"]\nservers = [\"xls\"]";
        let server = "[[server]]\nid = \"xls\"\ncommand = \"xls\"";
        assert!(Registry::parse(&base(language, server)).is_ok());

        let unknown = language.replace("[\"xls\"]", "[\"yls\"]");
        assert!(Registry::parse(&base(&unknown, server)).unwrap_err().contains("names server yls"));

        let download = |sha: &str, bin: &str| {
            format!(
                "{server}\n[server.install]\nkind = \"download\"\nversion = \"1\"\n[server.install.download.linux-x86_64]\n\
                 url = \"https://example.com/xls.gz\"\nsha256 = \"{sha}\"\nbin = \"{bin}\""
            )
        };
        assert!(Registry::parse(&base(language, &download(&"a".repeat(64), "xls"))).is_ok());
        assert!(Registry::parse(&base(language, &download("abc", "xls"))).unwrap_err().contains("sha256"));
        assert!(Registry::parse(&base(language, &download(&"a".repeat(64), "../xls"))).unwrap_err().contains("relative"));

        let typo = format!("{server}\nargz = []");
        assert!(Registry::parse(&base(language, &typo)).unwrap_err().contains("argz"));
    }
}
