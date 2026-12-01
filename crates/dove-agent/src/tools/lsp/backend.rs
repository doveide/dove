//! Where the `lsp` tool's language servers come from. Inside dove they are
//! the editor's own, so the agent and the user see the same server (dove
//! installs its backend with [`install`]); in the `flock` CLI this process
//! starts the server for a file's language itself ([`Standalone`]), found
//! the way dove's Toolchains page finds it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    thread,
};

use dove_lsp::{
    ApplyEditRequest, Backoff, Client, Event, LanguageServer, ServerConfig, ServerInfo, ServerState, lsp_types as lsp,
    path_to_uri, uri_to_path,
};

/// A language dove runs a server for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    C,
    Rust,
    Go,
    TypeScript,
    Python,
}

/// One way to run a language's server: what it's called, the program, its
/// arguments.
type Program = (&'static str, &'static str, &'static [&'static str]);

impl Language {
    /// By the file's extension.
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match extension.as_str() {
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "ipp" | "inl" | "m" | "mm" => Self::C,
            "rs" => Self::Rust,
            "go" => Self::Go,
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => Self::TypeScript,
            "py" | "pyi" => Self::Python,
            _ => return None,
        })
    }

    /// The project's language, by what is at its root.
    pub fn of_project(root: &Path) -> Option<Self> {
        let markers: [(&str, Self); 9] = [
            ("Cargo.toml", Self::Rust),
            ("go.mod", Self::Go),
            ("tsconfig.json", Self::TypeScript),
            ("package.json", Self::TypeScript),
            ("pyproject.toml", Self::Python),
            ("setup.py", Self::Python),
            ("compile_commands.json", Self::C),
            ("CMakeLists.txt", Self::C),
            ("meson.build", Self::C),
        ];
        markers.into_iter().find(|(marker, _)| root.join(marker).is_file()).map(|(_, language)| language)
    }

    /// What dove's editor calls it (`panes::language_for`).
    pub fn name(self) -> &'static str {
        match self {
            Self::C => "cpp",
            Self::Rust => "rust",
            Self::Go => "go",
            Self::TypeScript => "typescript",
            Self::Python => "python",
        }
    }

    /// The id `didOpen` gives the server for `path`.
    fn language_id(self, path: &Path) -> &'static str {
        let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
        match self {
            Self::C if extension == "c" => "c",
            Self::C => "cpp",
            Self::Rust => "rust",
            Self::Go => "go",
            Self::TypeScript => match extension {
                "tsx" => "typescriptreact",
                "js" | "mjs" | "cjs" => "javascript",
                "jsx" => "javascriptreact",
                _ => "typescript",
            },
            Self::Python => "python",
        }
    }

    /// The servers dove runs for it, in order of preference (as dove's
    /// `lsp::SPECS` has them).
    fn programs(self) -> &'static [Program] {
        match self {
            Self::C => &[("clangd", "clangd", &["--background-index", "--clang-tidy", "--header-insertion=never", "--log=error"])],
            Self::Rust => &[("rust-analyzer", "rust-analyzer", &[])],
            Self::Go => &[("gopls", "gopls", &[])],
            Self::TypeScript => &[("tsserver", "typescript-language-server", &["--stdio"])],
            Self::Python => &[("pyright", "pyright-langserver", &["--stdio"]), ("pylsp", "pylsp", &[])],
        }
    }
}

/// A running server.
#[derive(Clone)]
pub struct Server {
    /// The backend's own key for it.
    pub id: usize,
    /// "rust-analyzer".
    pub name: String,
    pub client: Client,
    pub info: Arc<ServerInfo>,
}

/// A file open at its server. Dropping it lets go of the file.
pub struct OpenDoc {
    pub server: Server,
    pub path: PathBuf,
    pub uri: lsp::Uri,
    /// The text the server has for the file, LF line breaks: what
    /// positions count in.
    pub text: String,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl OpenDoc {
    pub fn new(server: Server, path: PathBuf, text: String, release: Box<dyn FnOnce() + Send>) -> Self {
        let uri = path_to_uri(&path);
        Self { server, path, uri, text, release: Some(release) }
    }
}

impl Drop for OpenDoc {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// Something that takes a while to be there.
pub enum Ready<T> {
    Ready(T),
    /// Still starting; what it is doing.
    Starting(String),
}

/// What one file's server said about it.
pub struct FileDiagnostics {
    pub path: PathBuf,
    pub server: String,
    pub diagnostics: Vec<lsp::Diagnostic>,
}

/// Everything the servers of a workspace published.
pub struct Published {
    /// Changes with every publish.
    pub generation: u64,
    pub files: Vec<FileDiagnostics>,
}

/// While this lives, the server's `workspace/applyEdit` requests (from a
/// code action's command) come to the agent instead of being applied.
pub struct EditCapture {
    pub edits: smol::channel::Receiver<ApplyEditRequest>,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl EditCapture {
    pub fn new(edits: smol::channel::Receiver<ApplyEditRequest>, release: Box<dyn FnOnce() + Send>) -> Self {
        Self { edits, release: Some(release) }
    }
}

impl Drop for EditCapture {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// What one file last got from its server.
#[derive(Clone, Debug, Default)]
pub struct FileReport {
    /// How many times the server published for the file: changes with
    /// every publish.
    pub generation: u64,
    pub diagnostics: Vec<lsp::Diagnostic>,
}

/// A running server has a file's new text ([`LspBackend::push`]). While
/// this lives the file stays open at the server.
pub struct Pushed {
    /// "rust-analyzer".
    pub server: String,
    /// Whether the server had the file open before, so `before` is its
    /// whole view of the old text (else only what it checked on disk).
    pub was_open: bool,
    /// What the server had published for the file before the push.
    pub before: FileReport,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl Pushed {
    pub fn new(server: String, was_open: bool, before: FileReport, release: Box<dyn FnOnce() + Send>) -> Self {
        Self { server, was_open, before, release: Some(release) }
    }
}

impl Drop for Pushed {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// The language servers the `lsp` tool asks.
pub trait LspBackend: Send + Sync {
    /// Open `path` at the server for its language in the workspace at
    /// `root`, starting the server if it isn't running. `Err` when no server
    /// covers the file or the server can't run.
    fn open(&self, path: &Path, root: &Path) -> Result<Ready<OpenDoc>, String>;
    /// The server for `language` at `root`, started if needed.
    fn server(&self, language: Language, root: &Path) -> Result<Ready<Server>, String>;
    /// Tell the server `doc` was saved: checkers such as rust-analyzer's
    /// `cargo check` run on save.
    fn saved(&self, doc: &OpenDoc);
    /// What the servers at `root` published.
    fn published(&self, root: &Path) -> Published;
    fn capture_edits(&self, server: &Server) -> EditCapture;
    /// A file was written with `text` (LF line breaks): when a server for it
    /// already runs and is ready (at `root`, else at a root holding the
    /// file), give it the text and tell it the file was saved. Never starts
    /// a server. `None` when none is ready, or the server follows an editor
    /// that shows other text.
    fn push(&self, path: &Path, root: &Path, text: &str) -> Option<Pushed>;
    /// What the running server for `path` (found as [`Self::push`] finds
    /// it) last published for it. Never starts a server.
    fn report(&self, path: &Path, root: &Path) -> Option<FileReport>;
}

static INSTALLED: OnceLock<Arc<dyn LspBackend>> = OnceLock::new();
static STANDALONE: LazyLock<Standalone> = LazyLock::new(Standalone::default);

/// Make `backend` the one every session of this process asks (dove: the
/// editor's servers). Only the first call counts.
pub fn install(backend: Arc<dyn LspBackend>) {
    let _ = INSTALLED.set(backend);
}

/// Whether a backend was installed.
pub fn installed() -> bool {
    INSTALLED.get().is_some()
}

pub(crate) fn backend() -> &'static dyn LspBackend {
    match INSTALLED.get() {
        Some(backend) => &**backend,
        None => &*STANDALONE,
    }
}

pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        let a = a.to_string_lossy().replace('\\', "/");
        let b = b.to_string_lossy().replace('\\', "/");
        a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
    } else {
        a == b
    }
}

/// Whether `path` is `root` or lies inside it.
fn holds(root: &Path, path: &Path) -> bool {
    if cfg!(windows) {
        let root = root.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        let path = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        let root = root.trim_end_matches('/');
        path.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    } else {
        path.starts_with(root)
    }
}

/// Which of `roots` (the workspace roots servers run for) serves `path`
/// asked about from `root`: the one at `root`, else the deepest one that
/// holds the file.
pub fn root_for<'a>(roots: impl IntoIterator<Item = &'a Path>, root: &Path, path: &Path) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (index, candidate) in roots.into_iter().enumerate() {
        if same_path(candidate, root) {
            return Some(index);
        }
        let depth = candidate.components().count();
        if holds(candidate, path) && best.is_none_or(|(_, deepest)| depth > deepest) {
            best = Some((index, depth));
        }
    }
    best.map(|(index, _)| index)
}

// ---------------------------------------------------------------- standalone

/// Servers this process starts, one per language and workspace root, kept
/// for the life of the process.
#[derive(Default)]
pub struct Standalone {
    servers: Mutex<Vec<Arc<Running>>>,
}

struct Running {
    id: usize,
    language: Language,
    root: PathBuf,
    name: &'static str,
    server: LanguageServer,
    state: Mutex<RunState>,
}

#[derive(Default)]
struct RunState {
    docs: HashMap<String, Doc>,
    diagnostics: HashMap<String, (PathBuf, Vec<lsp::Diagnostic>)>,
    /// Publishes per URI.
    published: HashMap<String, u64>,
    /// Publishes of every file: what [`Published::generation`] counts.
    generation: u64,
    capture: Option<smol::channel::Sender<ApplyEditRequest>>,
}

struct Doc {
    uri: lsp::Uri,
    language_id: &'static str,
    version: i32,
    text: String,
    /// How many [`OpenDoc`]s hold it open.
    opens: usize,
}

impl Running {
    fn lock(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ready(&self) -> Result<Ready<Server>, String> {
        match self.server.state() {
            ServerState::Running => {}
            ServerState::Failed(reason) => return Err(format!("{} failed: {reason}", self.name)),
            ServerState::Stopped => return Err(format!("{} stopped", self.name)),
            _ => return Ok(Ready::Starting(format!("{} is starting", self.name))),
        }
        let (Some(client), Some(info)) = (self.server.client(), self.server.info()) else {
            return Ok(Ready::Starting(format!("{} is starting", self.name)));
        };
        Ok(Ready::Ready(Server { id: self.id, name: self.name.to_owned(), client, info }))
    }

    /// Open `path` at the server with `text`, or bring the text it has up
    /// to date, until the returned release runs. Whether the server had the
    /// file open already, and what it had published for it.
    fn hold(self: &Arc<Self>, server: &Server, path: &Path, text: &str) -> (bool, FileReport, Box<dyn FnOnce() + Send>) {
        let uri = path_to_uri(path);
        let key = uri.as_str().to_owned();
        let (was_open, before) = {
            let mut state = self.lock();
            let before = state.report(&key);
            let doc = state.docs.entry(key.clone()).or_insert_with(|| Doc {
                uri: uri.clone(),
                language_id: self.language.language_id(path),
                version: 0,
                text: String::new(),
                opens: 0,
            });
            let was_open = doc.opens > 0;
            if !was_open {
                doc.version += 1;
                doc.text = text.to_owned();
                let _ = server.client.did_open(uri, doc.language_id, doc.version, text.to_owned());
            } else if doc.text != text {
                doc.version += 1;
                doc.text = text.to_owned();
                let change = lsp::TextDocumentContentChangeEvent { range: None, range_length: None, text: text.to_owned() };
                let _ = server.client.did_change(uri, doc.version, vec![change]);
            }
            doc.opens += 1;
            (was_open, before)
        };
        let running = self.clone();
        let client = server.client.clone();
        let release = Box::new(move || {
            let mut state = running.lock();
            let Some(doc) = state.docs.get_mut(&key) else {
                return;
            };
            doc.opens -= 1;
            if doc.opens == 0
                && let Some(doc) = state.docs.remove(&key)
            {
                let _ = client.did_close(doc.uri);
            }
        });
        (was_open, before, release)
    }

    fn handle(&self, event: Event) {
        match event {
            // A (re)started server has no documents open.
            Event::Started(_) => {
                let client = self.server.client();
                let mut state = self.lock();
                for doc in state.docs.values_mut() {
                    doc.version += 1;
                    if let Some(client) = &client {
                        let _ = client.did_open(doc.uri.clone(), doc.language_id, doc.version, doc.text.clone());
                    }
                }
            }
            Event::Diagnostics(params) => {
                let Some(path) = uri_to_path(&params.uri) else {
                    return;
                };
                let mut state = self.lock();
                state.generation += 1;
                *state.published.entry(params.uri.as_str().to_owned()).or_default() += 1;
                let diagnostics: Vec<lsp::Diagnostic> = params
                    .diagnostics
                    .into_iter()
                    .filter(|diagnostic| diagnostic.severity != Some(lsp::DiagnosticSeverity::HINT))
                    .collect();
                if diagnostics.is_empty() {
                    state.diagnostics.remove(params.uri.as_str());
                } else {
                    state.diagnostics.insert(params.uri.as_str().to_owned(), (path, diagnostics));
                }
            }
            Event::ApplyEdit(request) => {
                let capture = self.lock().capture.clone();
                match capture {
                    Some(capture) => {
                        if let Err(error) = capture.try_send(request) {
                            error.into_inner().respond(false, Some("the agent wasn't waiting for an edit".into()));
                        }
                    }
                    None => request.respond(false, Some("the agent applies edits only for its own code actions".into())),
                }
            }
            Event::Crashed { .. } | Event::Failed(_) | Event::Stopped => {
                let mut state = self.lock();
                state.diagnostics.clear();
                state.generation += 1;
            }
        }
    }
}

impl RunState {
    fn report(&self, key: &str) -> FileReport {
        FileReport {
            generation: self.published.get(key).copied().unwrap_or(0),
            diagnostics: self.diagnostics.get(key).map(|(_, diagnostics)| diagnostics.clone()).unwrap_or_default(),
        }
    }
}

impl Standalone {
    fn running(&self, language: Language, root: &Path) -> Result<Arc<Running>, String> {
        let mut servers = self.servers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = servers.iter().find(|running| running.language == language && same_path(&running.root, root)) {
            return Ok(running.clone());
        }
        let programs = language.programs();
        let Some(((name, _, args), program)) =
            programs.iter().find_map(|entry| find_program(entry.1).map(|path| (entry, path)))
        else {
            let names: Vec<&str> = programs.iter().map(|(_, program, _)| *program).collect();
            return Err(format!("No language server for {} is installed ({} not found on PATH).", language.name(), names.join(" or ")));
        };
        let mut args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        if language == Language::C
            && let Some(dir) = compile_commands_dir(root)
        {
            args.push(format!("--compile-commands-dir={}", dir.display()));
        }
        let config = ServerConfig {
            name: (*name).to_owned(),
            program,
            args,
            root: root.to_path_buf(),
            initialization_options: None,
            settings: None,
            backoff: Backoff::default(),
        };
        let (server, events) = LanguageServer::start(config).map_err(|error| format!("Can't start {name}: {error}"))?;
        let running = Arc::new(Running {
            id: servers.len(),
            language,
            root: root.to_path_buf(),
            name,
            server,
            state: Mutex::default(),
        });
        let listener = running.clone();
        thread::Builder::new()
            .name(format!("lsp-tool-{name}"))
            .spawn(move || {
                while let Ok(event) = events.recv_blocking() {
                    listener.handle(event);
                }
            })
            .map_err(|error| format!("Can't start {name}: {error}"))?;
        servers.push(running.clone());
        Ok(running)
    }

    fn by_id(&self, id: usize) -> Option<Arc<Running>> {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner).get(id).cloned()
    }

    /// The server already running and ready for `path`; nothing starts.
    fn ready_for(&self, path: &Path, root: &Path) -> Option<(Arc<Running>, Server)> {
        let language = Language::of(path)?;
        let candidates: Vec<Arc<Running>> = self
            .servers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|running| running.language == language)
            .cloned()
            .collect();
        let running = candidates.get(root_for(candidates.iter().map(|running| running.root.as_path()), root, path)?)?.clone();
        match running.ready() {
            Ok(Ready::Ready(server)) => Some((running, server)),
            _ => None,
        }
    }
}

impl LspBackend for Standalone {
    fn open(&self, path: &Path, root: &Path) -> Result<Ready<OpenDoc>, String> {
        let language = Language::of(path).ok_or_else(|| no_server_for(path))?;
        let running = self.running(language, root)?;
        let server = match running.ready()? {
            Ready::Ready(server) => server,
            Ready::Starting(status) => return Ok(Ready::Starting(status)),
        };
        let raw = std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let text = crate::tools::util::normalize_to_lf(raw.strip_prefix('\u{feff}').unwrap_or(&raw)).into_owned();
        let (_, _, release) = running.hold(&server, path, &text);
        Ok(Ready::Ready(OpenDoc::new(server, path.to_path_buf(), text, release)))
    }

    fn server(&self, language: Language, root: &Path) -> Result<Ready<Server>, String> {
        self.running(language, root)?.ready()
    }

    fn saved(&self, doc: &OpenDoc) {
        let include = doc.server.info.save_includes_text().then(|| doc.text.clone());
        let _ = doc.server.client.did_save(doc.uri.clone(), include);
    }

    fn published(&self, root: &Path) -> Published {
        let servers = self.servers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut generation = 0;
        let mut files = Vec::new();
        for running in servers.iter().filter(|running| same_path(&running.root, root)) {
            let state = running.lock();
            generation += state.generation;
            for (path, diagnostics) in state.diagnostics.values() {
                files.push(FileDiagnostics {
                    path: path.clone(),
                    server: running.name.to_owned(),
                    diagnostics: diagnostics.clone(),
                });
            }
        }
        Published { generation, files }
    }

    fn capture_edits(&self, server: &Server) -> EditCapture {
        let (sender, receiver) = smol::channel::unbounded();
        let running = self.by_id(server.id);
        if let Some(running) = &running {
            running.lock().capture = Some(sender);
        }
        EditCapture::new(
            receiver,
            Box::new(move || {
                if let Some(running) = running {
                    running.lock().capture = None;
                }
            }),
        )
    }

    fn push(&self, path: &Path, root: &Path, text: &str) -> Option<Pushed> {
        let (running, server) = self.ready_for(path, root)?;
        if server.info.sync_kind() == lsp::TextDocumentSyncKind::NONE {
            return None;
        }
        let (was_open, before, release) = running.hold(&server, path, text);
        let include = server.info.save_includes_text().then(|| text.to_owned());
        let _ = server.client.did_save(path_to_uri(path), include);
        Some(Pushed::new(server.name, was_open, before, release))
    }

    fn report(&self, path: &Path, root: &Path) -> Option<FileReport> {
        let (running, _) = self.ready_for(path, root)?;
        let report = running.lock().report(path_to_uri(path).as_str());
        Some(report)
    }
}

pub(super) fn no_server_for(path: &Path) -> String {
    format!("No language server covers {} (dove runs clangd, rust-analyzer, gopls, typescript-language-server and pyright).", path.display())
}

/// Where `program` is installed: on `PATH`, then the usual install folders
/// (`~/.cargo/bin`, Go's, LLVM's). A rustup proxy whose component isn't
/// installed ("Unknown binary 'rust-analyzer.exe'") doesn't count.
fn find_program(program: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    if let Some(gobin) = std::env::var_os("GOBIN") {
        dirs.push(PathBuf::from(gobin));
    }
    if let Some(home) = crate::tools::util::home_dir() {
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join("go").join("bin"));
    }
    if cfg!(windows) {
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        dirs.push(program_files.join(r"LLVM\bin"));
        dirs.push(program_files.join(r"Go\bin"));
    }
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"].iter().map(|extension| format!("{program}.{extension}")).collect()
    } else {
        vec![program.to_owned()]
    };
    dirs.iter()
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .filter(|path| path.is_file())
        .find(|path| {
            let proxy = path.parent().is_some_and(|dir| dir.ends_with(Path::new(".cargo").join("bin")));
            !proxy || runs(path)
        })
}

/// Whether `program --version` succeeds.
fn runs(program: &Path) -> bool {
    let mut command = std::process::Command::new(program);
    command.arg("--version").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.status().is_ok_and(|status| status.success())
}

/// The folder of the newest `compile_commands.json` among the usual build
/// folders, for clangd.
fn compile_commands_dir(root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![root.to_path_buf(), root.join("build")];
    for parent in [root.join("build"), root.join("out").join("build")] {
        if let Ok(entries) = std::fs::read_dir(&parent) {
            candidates.extend(entries.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()));
        }
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        candidates.extend(
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir() && path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("cmake-build-"))),
        );
    }
    candidates
        .into_iter()
        .filter_map(|dir| {
            let modified = std::fs::metadata(dir.join("compile_commands.json")).ok()?.modified().ok()?;
            Some((modified, dir))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, dir)| dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_by_extension_and_project() {
        assert_eq!(Language::of(Path::new("src/main.rs")), Some(Language::Rust));
        assert_eq!(Language::of(Path::new("a/B.TSX")), Some(Language::TypeScript));
        assert_eq!(Language::of(Path::new("x.hpp")), Some(Language::C));
        assert_eq!(Language::of(Path::new("README.md")), None);
        assert_eq!(Language::TypeScript.language_id(Path::new("a.tsx")), "typescriptreact");
        assert_eq!(Language::C.language_id(Path::new("a.c")), "c");
        let dir = std::env::temp_dir().join(format!("dove-lsp-project-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Language::of_project(&dir), None);
        std::fs::write(dir.join("go.mod"), "module x\n").unwrap();
        assert_eq!(Language::of_project(&dir), Some(Language::Go));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(same_path(Path::new(r"C:\a\B"), Path::new("c:/a/b/")) || !cfg!(windows));
    }

    #[test]
    fn the_server_for_a_file_is_at_its_root_else_the_deepest_holding_it() {
        let roots = [Path::new("/w/app"), Path::new("/w"), Path::new("/other")];
        assert_eq!(root_for(roots, Path::new("/other"), Path::new("/w/app/src/a.rs")), Some(2));
        assert_eq!(root_for(roots, Path::new("/elsewhere"), Path::new("/w/app/src/a.rs")), Some(0));
        assert_eq!(root_for(roots, Path::new("/elsewhere"), Path::new("/w/lib.rs")), Some(1));
        assert_eq!(root_for(roots, Path::new("/elsewhere"), Path::new("/w-app/lib.rs")), None);
        assert_eq!(root_for([], Path::new("/w"), Path::new("/w/lib.rs")), None);
    }
}
