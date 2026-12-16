//! Opening one connection to a server: values resolved at connect time,
//! the child process or HTTP transport, the client side of the protocol
//! (roots, progress, list changes), and the first tool listing.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, PoisonError, mpsc as std_mpsc},
    time::{Duration, Instant},
};

use dove_llm::Json;
use dove_os::process::ProcessTree;
use process_wrap::tokio::ChildWrapper;
use rmcp::{
    ClientHandler, RoleClient, ServiceExt as _,
    model::{ClientConfig, ProgressNotificationParam},
    service::{NotificationContext, Peer, RequestContext, RunningService},
    transport::{StreamableHttpClientTransport, TokioChildProcess, streamable_http_client::StreamableHttpClientTransportConfig},
};
use tokio::{
    io::AsyncBufReadExt as _,
    sync::{mpsc::WeakUnboundedSender, oneshot},
};

use super::{
    builtin::Builtins,
    config::{McpServerConfig, McpTransport},
    hub::{Command, McpAuth, human_error},
    sse::LegacySse,
};

/// Characters of a server's instructions kept from `initialize`.
pub(super) const INSTRUCTIONS_CAP: usize = 4_000;
/// Lines of a local server's stderr kept: the last one goes in its failure
/// message, all of them in a run's "See its log".
const STDERR_TAIL: usize = 200;
/// Headers the HTTP transports set themselves.
const TRANSPORT_HEADERS: [&str; 4] = ["accept", "mcp-session-id", "mcp-protocol-version", "last-event-id"];

/// What a session's servers share: where they run and who signs them in.
pub(super) struct Context {
    /// Reported in `roots/list`; the first is the project directory.
    pub roots: Vec<PathBuf>,
    pub auth: Option<Arc<dyn McpAuth>>,
    /// The app's own servers ([`McpTransport::Builtin`]).
    pub builtins: Builtins,
}

impl Context {
    pub fn project_dir(&self) -> PathBuf {
        self.roots.first().cloned().unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
    }
}

/// A live connection.
pub(super) struct Connection {
    pub peer: Peer<RoleClient>,
    pub progress: Arc<ProgressRoutes>,
    pub tools: Vec<Json>,
    pub prompts: Vec<rmcp::model::Prompt>,
    pub instructions: Option<String>,
    /// Resolves when the connection ends, with why.
    pub closed: oneshot::Receiver<String>,
    stop: Option<rmcp::service::RunningServiceCancellationToken>,
    /// A local server's last stderr lines.
    pub stderr: Option<Arc<Mutex<Vec<String>>>>,
}

impl Connection {
    /// Close it and wait (at most `max`) for the transport to finish.
    pub async fn close(mut self, max: Duration) {
        if let Some(stop) = self.stop.take() {
            stop.cancel();
        }
        let _ = tokio::time::timeout(max, &mut self.closed).await;
    }
}

/// Why a connect failed.
#[derive(Debug)]
pub(super) enum Failure {
    /// The server wants a (new) sign-in.
    SignIn,
    /// The handshake or first listing took longer than the server's limit.
    TimedOut(String),
    /// A streamable-HTTP endpoint answered 4xx: maybe it only speaks the
    /// older HTTP+SSE transport.
    ClientError(String),
    Other(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Failure::SignIn => "the server needs sign-in".to_owned(),
            Failure::TimedOut(message) | Failure::ClientError(message) | Failure::Other(message) => message.clone(),
        }
    }
}

/// Where progress notifications of running calls go, by progress token.
#[derive(Default)]
pub(super) struct ProgressRoutes {
    routes: Mutex<HashMap<String, Route>>,
}

enum Route {
    Call(std_mpsc::Sender<String>),
    /// Lines that arrived before their call registered.
    Early(Vec<String>),
}

/// Unclaimed early progress kept at most, all tokens together.
const EARLY_TOKENS: usize = 32;

impl ProgressRoutes {
    pub fn register(&self, token: String, sink: std_mpsc::Sender<String>) {
        let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(Route::Early(lines)) = routes.remove(&token) {
            for line in lines {
                let _ = sink.send(line);
            }
        }
        routes.insert(token, Route::Call(sink));
    }

    pub fn remove(&self, token: &str) {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner).remove(token);
    }

    fn deliver(&self, token: String, line: String) {
        let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        match routes.get_mut(&token) {
            Some(Route::Call(sink)) => {
                let _ = sink.send(line);
            }
            Some(Route::Early(lines)) => lines.push(line),
            None => {
                if routes.values().filter(|route| matches!(route, Route::Early(_))).count() >= EARLY_TOKENS {
                    routes.retain(|_, route| matches!(route, Route::Call(_)));
                }
                routes.insert(token, Route::Early(vec![line]));
            }
        }
    }
}

/// A progress token as routing keys it.
pub(super) fn token_key(token: &rmcp::model::ProgressToken) -> String {
    serde_json::to_string(token).unwrap_or_default()
}

/// One progress notification as a line: `message (progress/total)`, or the
/// parts that exist.
pub(super) fn progress_line(progress: f64, total: Option<f64>, message: Option<&str>) -> String {
    let number = |value: f64| {
        if value.fract() == 0.0 && value.abs() < 1e15 { format!("{}", value as i64) } else { format!("{value}") }
    };
    let count = match total {
        Some(total) => format!("{}/{}", number(progress), number(total)),
        None => number(progress),
    };
    let message = message.map(|text| text.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|text| !text.is_empty());
    match message {
        Some(message) => format!("{message} ({count})"),
        None => count,
    }
}

/// dove's side of the protocol.
struct Client {
    info: ClientConfig,
    roots: Arc<Vec<PathBuf>>,
    progress: Arc<ProgressRoutes>,
    commands: WeakUnboundedSender<Command>,
}

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        self.info.clone()
    }

    #[allow(deprecated)]
    async fn list_roots(&self, _context: RequestContext<RoleClient>) -> Result<rmcp::model::ListRootsResult, rmcp::ErrorData> {
        let roots: Vec<Json> = self
            .roots
            .iter()
            .map(|root| {
                let name = root.file_name().map_or_else(|| root.to_string_lossy(), |name| name.to_string_lossy());
                serde_json::json!({ "uri": file_uri(root), "name": name })
            })
            .collect();
        serde_json::from_value(serde_json::json!({ "roots": roots }))
            .map_err(|error| rmcp::ErrorData::internal_error(error.to_string(), None))
    }

    async fn on_progress(&self, params: ProgressNotificationParam, _context: NotificationContext<RoleClient>) {
        let line = progress_line(params.progress, params.total, params.message.as_deref());
        self.progress.deliver(token_key(&params.progress_token), line);
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(commands) = self.commands.upgrade() {
            let _ = commands.send(Command::Relist);
        }
    }

    async fn on_prompt_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(commands) = self.commands.upgrade() {
            let _ = commands.send(Command::Relist);
        }
    }
}

fn client_info() -> ClientConfig {
    serde_json::from_value(serde_json::json!({
        "protocolVersion": "2025-11-25",
        "capabilities": { "roots": {} },
        "clientInfo": { "name": "dove", "version": env!("CARGO_PKG_VERSION") }
    }))
    .expect("a valid initialize request")
}

/// Connect `config` and list its tools, within its timeout. `legacy_sse`:
/// a remote server already found to need the HTTP+SSE transport.
pub(super) async fn connect(
    config: &McpServerConfig,
    cx: &Context,
    commands: WeakUnboundedSender<Command>,
    legacy_sse: bool,
) -> Result<Connection, Failure> {
    let started = Instant::now();
    let result = match &config.transport {
        McpTransport::Stdio { command, args, env, cwd } => {
            let cwd = cwd.clone().unwrap_or_else(|| cx.project_dir());
            within(config.timeout, connect_stdio(&config.name, command, args, env, &cwd, cx, commands)).await
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            let sse = legacy_sse || matches!(config.transport, McpTransport::Sse { .. });
            connect_remote(config, url, headers, sse, cx, commands).await
        }
        McpTransport::Builtin { id } => within(config.timeout, connect_builtin(id, cx, commands)).await,
    };
    match &result {
        Ok(_) => log::info!("MCP server {} connected in {} ms", config.name, started.elapsed().as_millis()),
        Err(failure) => {
            log::info!("MCP server {} didn't connect after {} ms: {}", config.name, started.elapsed().as_millis(), failure.message())
        }
    }
    result
}

/// `future` within `limit` (zero: no limit).
async fn within<T>(limit: Duration, future: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
    if limit.is_zero() {
        return future.await;
    }
    match tokio::time::timeout(limit, future).await {
        Ok(result) => result,
        Err(_) => Err(Failure::TimedOut(format!("no answer within {} ms (while connecting)", limit.as_millis()))),
    }
}

async fn connect_stdio(
    name: &str,
    command: &str,
    args: &[String],
    env: &[(String, String)],
    cwd: &Path,
    cx: &Context,
    commands: WeakUnboundedSender<Command>,
) -> Result<Connection, Failure> {
    let (transport, stderr) =
        spawn(command, args, env, cwd).map_err(|error| Failure::Other(format!("couldn't start `{command}`: {error}")))?;
    let tail = Arc::new(Mutex::new(Vec::<String>::new()));
    if let Some(stderr) = stderr {
        let (name, tail) = (name.to_owned(), tail.clone());
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log::debug!("MCP server {name}: {line}");
                let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                if tail.len() == STDERR_TAIL {
                    tail.remove(0);
                }
                tail.push(line);
            }
        });
    }
    match start(transport, cx, commands).await {
        Err(Failure::Other(message)) => {
            // Give the process a moment to finish writing why it stopped.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
            Err(match tail.iter().rev().find(|line| !line.trim().is_empty()) {
                Some(line) => Failure::Other(format!("{message}; the server said: {}", line.trim())),
                None => Failure::Other(message),
            })
        }
        Ok(mut connection) => {
            connection.stderr = Some(tail);
            Ok(connection)
        }
        result => result,
    }
}

/// Open the app's server `id` in memory and start the client on it.
async fn connect_builtin(id: &str, cx: &Context, commands: WeakUnboundedSender<Command>) -> Result<Connection, Failure> {
    let server = cx
        .builtins
        .iter()
        .find(|server| server.name() == id)
        .ok_or_else(|| Failure::Other(format!("dove has no built-in server `{id}` in this session")))?;
    let stream = server.open(&cx.project_dir()).await.map_err(|error| Failure::Other(format!("{error:#}")))?;
    start(stream, cx, commands).await
}

/// Start the server process: no console window, in a process tree
/// ([`ProcessTree`]) that ends whole when dove lets go of it, stdin/stdout
/// piped, stderr captured.
fn spawn(
    command: &str,
    args: &[String],
    env: &[(String, String)],
    cwd: &Path,
) -> std::io::Result<(TokioChildProcess, Option<tokio::process::ChildStderr>)> {
    let mut process = tokio::process::Command::new(program(command, env));
    for key in crate::tools::bash::env::scrubbed_env_vars() {
        process.env_remove(key);
    }
    process.args(args).envs(env.iter().map(|(key, value)| (key, value))).current_dir(cwd);
    let mut wrapped = process_wrap::tokio::CommandWrap::from(process);
    wrapped.wrap(Tree);
    wrapped.wrap(process_wrap::tokio::KillOnDrop);
    TokioChildProcess::builder(wrapped).stderr(Stdio::piped()).spawn()
}

/// Puts the server in a [`ProcessTree`] of its own.
#[derive(Debug)]
struct Tree;

impl process_wrap::tokio::CommandWrapper for Tree {
    fn pre_spawn(&mut self, command: &mut tokio::process::Command, _core: &process_wrap::tokio::CommandWrap) -> std::io::Result<()> {
        ProcessTree::prepare(command.as_std_mut());
        Ok(())
    }

    fn wrap_child(
        &mut self,
        mut inner: Box<dyn ChildWrapper>,
        _core: &process_wrap::tokio::CommandWrap,
    ) -> std::io::Result<Box<dyn ChildWrapper>> {
        let adopted = inner.id().ok_or_else(|| std::io::Error::other("the server ended at once")).and_then(ProcessTree::adopt_pid);
        match adopted {
            Ok(tree) => Ok(Box::new(TreeChild { inner, tree })),
            Err(error) => {
                let _ = inner.start_kill();
                Err(error)
            }
        }
    }
}

/// The server's process and its tree: killing it, or dropping it, kills
/// everything the server started.
#[derive(Debug)]
struct TreeChild {
    inner: Box<dyn ChildWrapper>,
    tree: ProcessTree,
}

impl ChildWrapper for TreeChild {
    fn inner(&self) -> &dyn ChildWrapper {
        self.inner.as_ref()
    }

    fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
        self.inner.as_mut()
    }

    fn into_inner(self: Box<Self>) -> Box<dyn ChildWrapper> {
        let TreeChild { inner, tree } = *self;
        // The tree is left to end with dove: dropping it would kill the child.
        std::mem::forget(tree);
        inner
    }

    fn start_kill(&mut self) -> std::io::Result<()> {
        self.tree.kill();
        Ok(())
    }
}

/// The program to run for `command`: a bare name is looked up on `PATH`
/// (the server's own `env` first, and its `PATHEXT` on Windows), so `npx`
/// finds `npx.cmd`.
fn program(command: &str, env: &[(String, String)]) -> PathBuf {
    let path = Path::new(command);
    if path.extension().is_some() || path.components().count() > 1 {
        return path.to_path_buf();
    }
    let var = |name: &str| {
        env.iter()
            .find(|(key, _)| dove_os::paths::same_text(key, name))
            .map(|(_, value)| std::ffi::OsString::from(value))
            .or_else(|| std::env::var_os(name))
    };
    let dirs = var("PATH").unwrap_or_default();
    dove_os::paths::which_on(command, &dirs, var("PATHEXT").as_deref()).unwrap_or_else(|| path.to_path_buf())
}

async fn connect_remote(
    config: &McpServerConfig,
    url: &str,
    headers: &[(String, String)],
    sse: bool,
    cx: &Context,
    commands: WeakUnboundedSender<Command>,
) -> Result<Connection, Failure> {
    let headers = header_map(&config.name, headers);
    let token = match &cx.auth {
        Some(auth) => token(auth.clone(), url).await,
        None => None,
    };
    let attempt = |token: Option<String>| {
        let headers = headers.clone();
        let commands = commands.clone();
        within(config.timeout, async move {
            if sse {
                let transport = LegacySse::open(url, headers, token.as_deref()).await?;
                start(transport, cx, commands).await
            } else {
                let mut transport =
                    StreamableHttpClientTransportConfig::with_uri(url).custom_headers(headers).reinit_on_expired_session(true);
                if let Some(token) = token {
                    transport = transport.auth_header(token);
                }
                start(StreamableHttpClientTransport::from_config(transport), cx, commands).await
            }
        })
    };
    match attempt(token.clone()).await {
        Err(Failure::SignIn) => {}
        result => return result,
    }
    // The server refused the token (or wants one): tell the login store
    // once and try again with whatever it has now.
    let (Some(auth), Some(_)) = (&cx.auth, token) else { return Err(Failure::SignIn) };
    let auth = auth.clone();
    let owned = url.to_owned();
    let _ = tokio::task::spawn_blocking(move || auth.rejected(&owned)).await;
    match self::token(cx.auth.clone().expect("checked above"), url).await {
        Some(fresh) => attempt(Some(fresh)).await,
        None => Err(Failure::SignIn),
    }
}

/// The login store's token for `url`, off the runtime thread.
async fn token(auth: Arc<dyn McpAuth>, url: &str) -> Option<String> {
    let url = url.to_owned();
    tokio::task::spawn_blocking(move || auth.token(&url)).await.ok().flatten()
}

/// Configured headers the transport can send: its own headers dropped, and
/// names or values HTTP can't carry left out (both logged, without values).
fn header_map(server: &str, headers: &[(String, String)]) -> HashMap<http::HeaderName, http::HeaderValue> {
    let mut map = HashMap::new();
    for (name, value) in headers {
        if TRANSPORT_HEADERS.iter().any(|reserved| name.eq_ignore_ascii_case(reserved)) {
            log::debug!("MCP server {server}: header {name} is the transport's own; the configured one is left out");
            continue;
        }
        match (http::HeaderName::try_from(name.as_str()), http::HeaderValue::try_from(value.as_str())) {
            (Ok(name), Ok(value)) => {
                map.insert(name, value);
            }
            _ => log::warn!("MCP server {server}: header {name} is not a valid HTTP header; left out"),
        }
    }
    map
}

/// Serve the client over `transport` and list the server's tools.
async fn start<T, E, A>(transport: T, cx: &Context, commands: WeakUnboundedSender<Command>) -> Result<Connection, Failure>
where
    T: rmcp::transport::IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let progress = Arc::new(ProgressRoutes::default());
    let client = Client { info: client_info(), roots: Arc::new(cx.roots.clone()), progress: progress.clone(), commands };
    let service: RunningService<RoleClient, Client> = client.serve(transport).await.map_err(|error| {
        if error.is_authorization_required() || error.auth_challenge().is_some() {
            return Failure::SignIn;
        }
        classify(&error_chain(&error), true)
    })?;
    let peer = service.peer().clone();
    let tools = match peer.list_all_tools().await {
        Ok(tools) => tools.iter().filter_map(|tool| serde_json::to_value(tool).ok()).collect(),
        Err(error) => {
            let _ = service.cancel().await;
            return Err(classify(&error_chain(&error), true));
        }
    };
    let prompts = if service.peer_info().is_some_and(|info| info.capabilities.prompts.is_some()) {
        match peer.list_all_prompts().await {
            Ok(prompts) => prompts,
            Err(error) => {
                log::debug!("MCP server prompts/list failed (skipping prompts): {error}");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let instructions = service.peer_info().and_then(|info| info.instructions.clone()).and_then(|text| cap_instructions(&text));
    let stop = Some(service.cancellation_token());
    let (closed_tx, closed) = oneshot::channel();
    tokio::spawn(async move {
        let why = match service.waiting().await {
            Ok(rmcp::service::QuitReason::Cancelled) => "the connection was closed".to_owned(),
            Ok(_) => "the server closed the connection".to_owned(),
            Err(error) => format!("the connection failed ({error})"),
        };
        let _ = closed_tx.send(why);
    });
    Ok(Connection { peer, progress, tools, prompts, instructions, closed, stop, stderr: None })
}

/// A connect error's text and its class.
fn classify(chain: &str, connecting: bool) -> Failure {
    let lower = chain.to_lowercase();
    if lower.contains("401") || lower.contains("403") || lower.contains("unauthorized") || lower.contains("auth required") {
        return Failure::SignIn;
    }
    let message = human_error(chain);
    let message = if connecting && !message.ends_with("(while connecting)") { format!("{message} (while connecting)") } else { message };
    match client_error_status(chain) {
        Some(_) => Failure::ClientError(message),
        None => Failure::Other(message),
    }
}

/// A 4xx status other than 401/403 in an HTTP error's text.
fn client_error_status(chain: &str) -> Option<u16> {
    let at = chain.find("HTTP 4")?;
    let status: u16 = chain.get(at + 5..at + 8)?.parse().ok()?;
    (status != 401 && status != 403).then_some(status)
}

/// An error with its sources, `outer: inner: ...` (repeats dropped).
pub(super) fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut parts: Vec<String> = vec![error.to_string()];
    let mut source = error.source();
    while let Some(inner) = source {
        let text = inner.to_string();
        if !parts.iter().any(|part| part.contains(&text)) {
            parts.push(text);
        }
        source = inner.source();
    }
    parts.join(": ")
}

/// `text` trimmed and capped at [`INSTRUCTIONS_CAP`] characters; `None`
/// when empty.
pub(super) fn cap_instructions(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match text.char_indices().nth(INSTRUCTIONS_CAP) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    })
}

/// A directory as a `file:` URI (RFC 8089): `file:///C:/a%20b` for a drive
/// path, `file://host/share/x` for UNC, `file:///x` on Unix.
pub(super) fn file_uri(path: &Path) -> String {
    file_uri_of(&path.to_string_lossy(), dove_os::paths::DRIVES)
}

pub(super) fn file_uri_of(path: &str, windows: bool) -> String {
    let encode = |text: &str| {
        let mut out = String::with_capacity(text.len());
        for byte in text.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => out.push(byte as char),
                _ => out.push_str(&format!("%{byte:02X}")),
            }
        }
        out
    };
    if !windows {
        return format!("file://{}", encode(path));
    }
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("//?/UNC/").map(|rest| format!("//{rest}")).unwrap_or(path);
    let path = path.strip_prefix("//?/").map(str::to_owned).unwrap_or(path);
    match path.strip_prefix("//") {
        Some(unc) => format!("file://{}", encode(unc)),
        None => format!("file:///{}", encode(path.trim_start_matches('/'))),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn file_uris() {
        assert_eq!(file_uri_of(r"C:\Users\me\My Project", true), "file:///C:/Users/me/My%20Project");
        assert_eq!(file_uri_of(r"\\?\C:\work\a#b", true), "file:///C:/work/a%23b");
        assert_eq!(file_uri_of(r"\\server\share\dir", true), "file://server/share/dir");
        assert_eq!(file_uri_of(r"\\?\UNC\server\share\dir", true), "file://server/share/dir");
        assert_eq!(file_uri_of("/home/me/a b/ü", false), "file:///home/me/a%20b/%C3%BC");
    }

    #[test]
    fn progress_lines() {
        assert_eq!(progress_line(3.0, Some(10.0), Some("  Indexing\n files ")), "Indexing files (3/10)");
        assert_eq!(progress_line(0.5, None, Some("Half")), "Half (0.5)");
        assert_eq!(progress_line(2.0, Some(4.0), None), "2/4");
        assert_eq!(progress_line(7.0, None, Some("   ")), "7");
    }

    #[test]
    fn instructions_are_capped_by_characters() {
        assert_eq!(cap_instructions("  \n "), None);
        assert_eq!(cap_instructions(" hi "), Some("hi".to_owned()));
        let long = "é".repeat(INSTRUCTIONS_CAP + 10);
        let capped = cap_instructions(&long).unwrap();
        assert_eq!(capped.chars().count(), INSTRUCTIONS_CAP + 1);
        assert!(capped.ends_with('…'));
    }

    #[test]
    fn reserved_and_invalid_headers_are_left_out() {
        let headers = [
            ("Accept".to_owned(), "text/plain".to_owned()),
            ("mcp-session-id".to_owned(), "x".to_owned()),
            ("MCP-Protocol-Version".to_owned(), "1".to_owned()),
            ("Last-Event-ID".to_owned(), "1".to_owned()),
            ("bad name".to_owned(), "v".to_owned()),
            ("X-Ok".to_owned(), "bad\nvalue".to_owned()),
            ("X-Api-Key".to_owned(), "k".to_owned()),
        ];
        let map = header_map("s", &headers);
        assert_eq!(map.len(), 1);
        let kept: Vec<(&str, &str)> = map.iter().map(|(name, value)| (name.as_str(), value.to_str().unwrap())).collect();
        assert_eq!(kept, [("x-api-key", "k")]);
    }

    #[test]
    fn connect_errors_are_classified() {
        assert!(matches!(classify("Transport error: HTTP 401 Unauthorized", true), Failure::SignIn));
        assert!(matches!(classify("unexpected server response: HTTP 405 Method Not Allowed: ", true), Failure::ClientError(_)));
        match classify("connection closed: initialize response", true) {
            Failure::Other(message) => assert!(message.ends_with("(while connecting)"), "{message}"),
            other => panic!("{other:?}"),
        }
    }
}
