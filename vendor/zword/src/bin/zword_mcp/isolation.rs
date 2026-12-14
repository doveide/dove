//! The server's use of worker processes (`zword::isolation`): which tools
//! run in a worker, the command-line options, the worker entry point and
//! the dispatch hook in `call_tool`.
//!
//! Split. A tool runs in a worker when it may open an input file or a
//! stored snapshot: imports, identification, discovery and index builds,
//! decompilation, sweeps, emulation, debug-info loading, container
//! materialisation and every read that decodes image bytes. That is every
//! tool except these, which stay in the server process:
//! - `debug_*`: they talk to a debugger the user started, keep per-session
//!   connections, and parse no input file;
//! - `list_store` and `discover_tools`: they list store records and tool
//!   schemas.
//! A tool that is not known here runs in a worker. Background jobs (sweep
//! jobs, index preparation) run in the worker that started them; their
//! status and cancel calls are sent to that worker.

use std::{
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rmcp::{
    ServerHandler,
    model::{CallToolRequestParams, CallToolResponse, CallToolResult},
    service::{RequestContext, RoleServer},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use zword::isolation::{
    self,
    os_limits::Limits,
    pool::{Call, Class, Deadlines, Outcome, Pool, PoolConfig, Route},
    worker::{self, TEST_HOOK_TOOL},
};

use super::{Cli, State, Zword, busy};

/// Blocking threads of a worker's runtime. Each reserves a full stack.
const WORKER_BLOCKING_THREADS: usize = 64;

#[derive(clap::Args, Clone, Debug)]
pub(crate) struct IsolationArgs {
    /// Run every tool in the server process instead of in analysis worker
    /// processes. For debugging: a stack overflow, an allocation failure or
    /// a hang while parsing an input then stops or stalls every client.
    #[arg(long)]
    in_process: bool,

    /// Analysis worker processes (concurrent analysis calls). Defaults to --jobs.
    /// One starts with the server; the others start when concurrent calls
    /// need them.
    #[arg(long)]
    workers: Option<usize>,

    /// Seconds an analysis worker beyond the first may stay idle before it
    /// exits; 0 keeps every worker that started.
    #[arg(long, default_value_t = 120)]
    worker_idle_secs: u64,

    /// Memory limit of each worker in MiB. Defaults to half of physical
    /// memory shared by the workers, at least 1024 and at most 4096 each.
    #[arg(long)]
    worker_memory_mb: Option<u64>,

    /// CPU-time limit of each worker process in seconds, summed over its
    /// life; 0 for none. A worker past it is replaced.
    #[arg(long, default_value_t = 6 * 3600)]
    worker_cpu_secs: u64,

    /// Stack of each analysis thread in a worker, in MiB.
    #[arg(long, default_value_t = 32)]
    worker_stack_mb: u64,

    /// Wall-clock deadlines per tool class, as class=seconds pairs separated
    /// by commas: read (default 300), analysis (900), long (3600: imports,
    /// sweeps, index builds, materialisation, diffs).
    #[arg(long, default_value = "")]
    worker_deadline_secs: String,

    /// Internal: run as an analysis worker of a parent server.
    #[arg(long, hide = true)]
    worker_process: bool,

    /// Internal: the worker's slot in its parent's pool.
    #[arg(long, hide = true)]
    worker_slot: Option<usize>,

    /// Internal, debug builds only: offer the containment test tool.
    #[arg(long, hide = true)]
    worker_test_hooks: bool,
}

/// dove patch: the pool belongs to one server's state, not to the process
/// (it was a `static POOL`), so a program can run more than one server, each
/// with its own store and import roots. A pool started lazily is started by
/// the first call that needs a worker.
#[derive(Default)]
pub(crate) struct PoolSlot {
    pending: Mutex<Option<(PoolConfig, bool)>>,
    started: OnceLock<Option<(Arc<Pool>, bool)>>,
}

impl PoolSlot {
    fn get(&self) -> Option<&(Arc<Pool>, bool)> {
        self.started
            .get_or_init(|| {
                let pending = self.pending.lock().ok()?.take()?;
                Some((Pool::start(pending.0), pending.1))
            })
            .as_ref()
    }
}

/// dove patch: the command line of a worker when the server runs inside
/// another program (`embed::Host`): its executable, and the arguments that
/// come before the worker's own (the program's worker switch).
#[derive(Clone, Debug)]
pub struct WorkerCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

fn limits(args: &IsolationArgs, workers: usize) -> Result<Limits> {
    const MIB: u64 = 1024 * 1024;
    ensure!(
        (1..=1024).contains(&args.worker_stack_mb),
        "worker-stack-mb must be between 1 and 1024"
    );
    let memory_bytes = match args.worker_memory_mb {
        Some(mb) => {
            ensure!(mb >= 64, "worker-memory-mb must be at least 64");
            mb.saturating_mul(MIB)
        }
        None => isolation::default_memory_limit(workers),
    };
    let stack_bytes = args.worker_stack_mb * MIB;
    Ok(Limits {
        memory_bytes,
        cpu: (args.worker_cpu_secs > 0).then(|| Duration::from_secs(args.worker_cpu_secs)),
        stack_bytes,
        data_headroom_bytes: (WORKER_BLOCKING_THREADS as u64 + 4) * stack_bytes,
    })
}

fn deadlines(text: &str) -> Result<Deadlines> {
    let mut deadlines = Deadlines::default();
    for pair in text
        .split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
    {
        let (class, seconds) = pair
            .split_once('=')
            .context("worker-deadline-secs takes class=seconds pairs")?;
        let seconds: u64 = seconds
            .trim()
            .parse()
            .with_context(|| format!("worker-deadline-secs: {pair}"))?;
        ensure!(
            (1..=7 * 24 * 3600).contains(&seconds),
            "worker-deadline-secs: {pair} is out of range"
        );
        let value = Duration::from_secs(seconds);
        match class.trim() {
            "read" => deadlines.read = value,
            "analysis" => deadlines.analysis = value,
            "long" => deadlines.long = value,
            other => anyhow::bail!("worker-deadline-secs: unknown class {other}"),
        }
    }
    Ok(deadlines)
}

/// dove patch: whether the command line is an analysis worker's, for
/// `embed`, which cannot read the private flag. The bin does not use it.
#[allow(dead_code)]
pub(crate) fn is_worker(cli: &Cli) -> bool {
    cli.isolation.worker_process
}

/// In worker mode: apply the limits and wait for the parent's start
/// message, before anything opens the store. Returns the notes for the
/// ready message; `None` for a server.
pub(crate) fn prepare_worker(cli: &Cli) -> Result<Option<Vec<String>>> {
    let args = &cli.isolation;
    if !args.worker_process {
        ensure!(
            !args.worker_test_hooks || cfg!(debug_assertions),
            "worker-test-hooks exists only in debug builds"
        );
        return Ok(None);
    }
    ensure!(cli.listen.is_none(), "a worker does not listen");
    let limits = limits(args, args.workers.unwrap_or(cli.jobs))?;
    let mut notes = isolation::os_limits::apply_in_worker(&limits);
    notes.push(format!(
        "analysis thread stack {} bytes",
        limits.stack_bytes
    ));
    worker::await_start()?;
    Ok(Some(notes))
}

/// The runtime: two core threads as before; in a worker, analysis threads
/// with the large explicit stack.
pub(crate) fn runtime(cli: &Cli) -> Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.worker_threads(2).enable_all();
    if cli.isolation.worker_process {
        let stack = usize::try_from(cli.isolation.worker_stack_mb * 1024 * 1024)?;
        builder
            .thread_stack_size(stack)
            .max_blocking_threads(WORKER_BLOCKING_THREADS);
    }
    Ok(builder.build()?)
}

/// Start the worker pool of a server, unless the server runs in process.
/// dove patch: `embedded` names the worker command of a server inside
/// another program; its pool starts with the first call that needs it.
pub(crate) fn start_pool(
    cli: &Cli,
    state: &Arc<State>,
    bootstrap: bool,
    embedded: Option<&WorkerCommand>,
) -> Result<()> {
    let args = &cli.isolation;
    if args.in_process {
        eprintln!("zword-mcp: --in-process: tools run in the server process, without isolation");
        return Ok(());
    }
    if bootstrap {
        eprintln!(
            "zword-mcp: a bootstrap capsule store runs in the server process, without worker isolation"
        );
        return Ok(());
    }
    let workers = args.workers.unwrap_or(cli.jobs);
    ensure!(
        (1..=super::MAX_WORKERS).contains(&workers),
        "workers must be between 1 and {}",
        super::MAX_WORKERS
    );
    let limits = limits(args, workers)?;
    let deadlines = deadlines(&args.worker_deadline_secs)?;
    // dove patch: an embedded server's workers start with its program's
    // worker switch.
    let mut worker_args: Vec<OsString> = embedded
        .map(|command| command.args.clone())
        .unwrap_or_default();
    worker_args.extend([
        "--store".into(),
        cli.store.clone().into(),
        "--max-input-bytes".into(),
        cli.max_input_bytes.to_string().into(),
        "--jobs".into(),
        cli.jobs.to_string().into(),
        "--tools".into(),
        cli.tools.clone().into(),
        "--workers".into(),
        workers.to_string().into(),
        "--worker-memory-mb".into(),
        (limits.memory_bytes / (1024 * 1024)).to_string().into(),
        "--worker-cpu-secs".into(),
        args.worker_cpu_secs.to_string().into(),
        "--worker-stack-mb".into(),
        args.worker_stack_mb.to_string().into(),
        "--worker-process".into(),
    ]);
    if let Some(sweep) = cli.sweep_jobs {
        worker_args.extend(["--sweep-jobs".into(), sweep.to_string().into()]);
    }
    if let Some(per_binary) = cli.jobs_per_binary {
        worker_args.extend(["--jobs-per-binary".into(), per_binary.to_string().into()]);
    }
    if cli.structured_content {
        worker_args.push("--structured-content".into());
    }
    // Every option that decides what a tool may open, write or trust: a
    // worker must answer as the server would (the security options).
    for root in &cli.import_root {
        worker_args.extend(["--import-root".into(), root.clone().into()]);
    }
    for sid in &cli.trust_windows_sid {
        worker_args.extend(["--trust-windows-sid".into(), sid.clone().into()]);
    }
    if zword::windows_path_trust::strict_path_trust() {
        worker_args.push("--strict-path-trust".into());
    }
    if cli.hydrate_received {
        worker_args.push("--hydrate-received".into());
    }
    if cli.recompute_unauthenticated {
        worker_args.push("--recompute-unauthenticated".into());
    }
    if let Some(directory) = &cli.patch_output_dir {
        worker_args.extend(["--patch-output-dir".into(), directory.clone().into()]);
    }
    if let Some(symbol_path) = &cli.symbol_path {
        worker_args.extend(["--symbol-path".into(), symbol_path.into()]);
    }
    let hooks = args.worker_test_hooks && cfg!(debug_assertions);
    if hooks {
        worker_args.push("--worker-test-hooks".into());
    }
    // dove patch: weak, so the pool (held by the state) does not keep the
    // state alive; a server's workers end with its state.
    let resolver = Arc::downgrade(state);
    let program = match embedded {
        Some(command) => command.program.clone(),
        None => std::env::current_exe().context("locating the zword-mcp executable")?,
    };
    let config = PoolConfig {
        program,
        args: worker_args,
        workers,
        warm: 1,
        idle_exit: (args.worker_idle_secs > 0).then(|| Duration::from_secs(args.worker_idle_secs)),
        limits: limits.clone(),
        deadlines,
        cancel_grace: Duration::from_secs(2),
        max_input_bytes: cli.max_input_bytes,
        resolve_path: Some(Arc::new(move |path: &str| {
            resolver
                .upgrade()?
                .import_file(path)
                .ok()
                .map(|(_, file)| file)
        })),
        check_reply: Arc::new(|value: &Value| {
            CallToolResult::deserialize(value)
                .map(|_| ())
                .map_err(|error| format!("not a tool result: {error}"))
        }),
    };
    if embedded.is_some() {
        if let Ok(mut pending) = state.pool.pending.lock() {
            *pending = Some((config, hooks));
        }
        return Ok(());
    }
    let pool = Pool::start(config);
    eprintln!(
        "zword-mcp: up to {workers} analysis worker processes (1 kept warm, others on demand), {} MiB memory limit each, deadlines read {} s, analysis {} s, long {} s",
        limits.memory_bytes / (1024 * 1024),
        deadlines.read.as_secs(),
        deadlines.analysis.as_secs(),
        deadlines.long.as_secs(),
    );
    let _ = state.pool.started.set(Some((pool, hooks)));
    Ok(())
}

const IN_PROCESS: &[&str] = &[
    "list_store",
    "discover_tools",
    "session_info",
    "show_in_gui",
    "set_session_focus",
];
const ATTACHED: &[&str] = &["sweep_job_status", "cancel_sweep", "dex_sweep_progress"];
const STICKY: &[&str] = &["start_sweep", "run_dex_sweep_slice"];
const LONG: &[&str] = &[
    "import_artifact",
    "prepare_binary",
    "prepare_sweep",
    "run_sweep_slice",
    "start_sweep",
    "prepare_cil_sweep",
    "run_cil_sweep_slice",
    "prepare_dex_sweep",
    "run_dex_sweep_slice",
    "prepare_jvm_sweep",
    "run_jvm_sweep_slice",
    "prepare_wasm_sweep",
    "run_wasm_sweep_slice",
    "build_reference_index",
    "build_string_index",
    "build_source_symbol_index",
    "index_source_directory",
    "diff_binaries",
    "materialize_member",
    "materialize_slice",
    "materialize_img4_payload",
    "materialize_dmg_volume",
    "materialize_apfs_file",
    "materialize_hfs_file",
    "apple_firmware",
    "apple_platform",
    "dyld_cache",
    "kernelcache",
    "kernelcache_select_kext",
    "interop_import",
    "load_debug_info",
    "apply_signatures",
    "patch_write",
];

/// Where a call runs: `None` in the server process, otherwise its deadline
/// class and route in the pool.
fn routing(
    name: &str,
    arguments: Option<&Map<String, Value>>,
    hooks: bool,
) -> Option<(Class, Route)> {
    // Compact sessions name the canonical tool inside the arguments.
    let tool = if matches!(name, "invoke_tool" | "invoke_read_tool") {
        arguments
            .and_then(|arguments| arguments.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(name)
    } else {
        name
    };
    let inner = || {
        if tool == name {
            arguments
        } else {
            arguments
                .and_then(|arguments| arguments.get("arguments"))
                .and_then(Value::as_object)
        }
    };
    if tool == TEST_HOOK_TOOL {
        // The read deadline, so a test can shorten it without shortening
        // the deadline of the real calls it makes.
        return hooks.then_some((Class::Read, Route::Analysis));
    }
    if tool.starts_with("debug_") || IN_PROCESS.contains(&tool) {
        return None;
    }
    let cancel = tool == "run_dex_sweep_slice"
        && inner()
            .and_then(|arguments| arguments.get("cancel"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let route = if ATTACHED.contains(&tool) || cancel {
        Route::Attached
    } else if STICKY.contains(&tool) {
        Route::Sticky
    } else {
        Route::Analysis
    };
    let class = if route == Route::Attached
        || tool.starts_with("read_")
        || tool.ends_with("_progress")
        || matches!(
            tool,
            "annotations" | "types" | "patches" | "signature_matches"
        ) {
        Class::Read
    } else if LONG.contains(&tool) {
        Class::Long
    } else {
        Class::Analysis
    };
    Some((class, route))
}

/// The dispatch hook of `call_tool`: run the call in a worker when the
/// server has a pool and the tool is isolated. `None`: run it here.
pub(crate) async fn forward(
    state: &State,
    request: &CallToolRequestParams,
    context: &RequestContext<RoleServer>,
    local_client_id: Option<u64>,
    use_compact_gateway: bool,
) -> Option<CallToolResponse> {
    let (pool, hooks) = state.pool.get()?;
    let (class, route) = routing(&request.name, request.arguments.as_ref(), *hooks)?;
    let client = if let Some(id) = local_client_id {
        format!("local:{id}")
    } else {
        context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.headers.get("mcp-session-id"))
            .and_then(|value| value.to_str().ok())
            .map_or_else(|| "stdio".to_owned(), |session| format!("http:{session}"))
    };
    // A compact session's invoke_tool names the tool that runs, and its
    // arguments name the input.
    let subject = matches!(request.name.as_ref(), "invoke_tool" | "invoke_read_tool")
        .then(|| {
            let arguments = request.arguments.as_ref()?;
            let name = arguments.get("name")?.as_str()?.to_owned();
            let inner = arguments
                .get("arguments")
                .and_then(Value::as_object)
                .cloned();
            Some((name, inner))
        })
        .flatten();
    let call = Call {
        client,
        tool: request.name.to_string(),
        arguments: request.arguments.clone(),
        subject,
        class,
        route,
    };
    let call = if use_compact_gateway && call.subject.is_none() {
        via_compact_gateway(call, "invoke_tool")
    } else {
        call
    };
    // dove patch: race `pool.call` against `context.ct.cancelled()` so an
    // MCP `notifications/cancelled` drops the call future and frees the worker slot.
    let outcome = tokio::select! {
        outcome = pool.call(call) => outcome,
        _ = context.ct.cancelled() => {
            return Some(CallToolResponse::Complete(CallToolResult::structured_error(json!({
                "status": "cancelled",
                "error": "cancelled",
                "message": "The call was cancelled.",
            }))));
        }
    };
    Some(CallToolResponse::Complete(match outcome {
        Outcome::Reply(value) => serde_json::from_value(value).unwrap_or_else(|error| {
            CallToolResult::structured_error(json!({
                "status": "failed",
                "error": "worker_exited",
                "reason": "malformed_reply",
                "message": format!("worker_exited: malformed_reply. {error}"),
            }))
        }),
        Outcome::Failed(value) => CallToolResult::structured_error(value),
        Outcome::Busy => busy(),
    }))
}

fn via_compact_gateway(mut call: Call, gateway: &str) -> Call {
    let tool = std::mem::replace(&mut call.tool, gateway.to_owned());
    let arguments = call.arguments.take();
    let inner = json!({
        "name": tool,
        "arguments": arguments.as_ref().cloned().unwrap_or_default(),
    });
    call.arguments = inner.as_object().cloned();
    call.subject = Some((tool, arguments));
    call
}

/// Snapshot a sweep owned by an isolated worker. The binary ID selects
/// the existing sticky worker, just as sweep_job_status does for a client.
pub(super) async fn local_sweep_status(
    state: &State,
    binary_id: &str,
    sweep_id: &str,
    compact_worker: bool,
) -> Option<CallToolResult> {
    let (pool, _) = state.pool.get()?;
    let arguments = json!({"binary_id": binary_id, "sweep_id": sweep_id});
    let call = Call {
        client: "local-session-progress".to_owned(),
        tool: "sweep_job_status".to_owned(),
        arguments: arguments.as_object().cloned(),
        subject: None,
        class: Class::Read,
        route: Route::Attached,
    };
    let call = if compact_worker {
        via_compact_gateway(call, "invoke_read_tool")
    } else {
        call
    };
    let outcome = pool.call(call).await;
    match outcome {
        Outcome::Reply(value) => serde_json::from_value(value).ok(),
        Outcome::Failed(value) => Some(CallToolResult::structured_error(value)),
        Outcome::Busy => None,
    }
}

/// Worker mode: serve the parent's calls with this process's tools.
pub(crate) async fn serve_worker(zword: Zword, notes: Vec<String>, cli: &Cli) -> Result<()> {
    use tokio::io::AsyncReadExt;

    // A request context needs a peer; this one is connected to an
    // in-memory pipe whose other end discards what tools send.
    let state = zword.state.clone();
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let running = rmcp::service::serve_directly(zword.clone(), tokio::io::split(ours), None);
    let peer = running.peer().clone();
    tokio::spawn(async move {
        let _running = running;
        let mut theirs = theirs;
        let mut sink = vec![0_u8; 16 * 1024];
        while theirs.read(&mut sink).await.is_ok_and(|read| read > 0) {}
    });
    let next = Arc::new(std::sync::atomic::AtomicI64::new(1));
    let dispatch: worker::Dispatch = Arc::new(move |tool, arguments| {
        let id = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let context = RequestContext::new(rmcp::model::NumberOrString::Number(id), peer.clone());
        let cancel = context.ct.clone();
        let zword = zword.clone();
        let running = async move {
            let mut request = CallToolRequestParams::new(tool);
            if let Some(arguments) = arguments {
                request = request.with_arguments(arguments);
            }
            let result = match ServerHandler::call_tool(&zword, request, context).await {
                Ok(CallToolResponse::Complete(result)) => result,
                Ok(_) => CallToolResult::structured_error(json!({
                    "status": "unsupported",
                    "message": "the tool asked for client input, which a worker cannot relay",
                })),
                Err(error) => CallToolResult::structured_error(json!({
                    "status": "failed",
                    "message": error.message,
                })),
            };
            serde_json::to_value(result).unwrap_or(Value::Null)
        };
        (
            Box::new(move || cancel.cancel()) as Box<dyn FnOnce() + Send>,
            Box::pin(running) as _,
        )
    });
    let hooks = cli.isolation.worker_test_hooks && cfg!(debug_assertions);
    worker::serve(dispatch, Arc::new(move || state.quiescent()), notes, hooks).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_route_by_what_they_read() {
        let route = |name: &str, arguments: Value| routing(name, arguments.as_object(), false);
        assert_eq!(route("debug_open", json!({})), None);
        assert_eq!(route("list_store", json!({})), None);
        assert_eq!(
            route("decompile", json!({"path": "a"})),
            Some((Class::Analysis, Route::Analysis))
        );
        assert_eq!(
            route("start_sweep", json!({"path": "a"})),
            Some((Class::Long, Route::Sticky))
        );
        assert_eq!(
            route("sweep_job_status", json!({})),
            Some((Class::Read, Route::Attached))
        );
        assert_eq!(
            route("run_dex_sweep_slice", json!({"cancel": true})),
            Some((Class::Read, Route::Attached))
        );
        assert_eq!(
            route("read_decompilation", json!({})),
            Some((Class::Read, Route::Analysis))
        );
        assert_eq!(
            route(
                "invoke_tool",
                json!({"name": "debug_read", "arguments": {}})
            ),
            None
        );
        assert_eq!(
            route(
                "invoke_tool",
                json!({"name": "import_artifact", "arguments": {}})
            ),
            Some((Class::Long, Route::Analysis))
        );
        assert_eq!(route(TEST_HOOK_TOOL, json!({})), None);
        // A tool this table does not know is isolated.
        assert_eq!(
            route("some_future_tool", json!({})),
            Some((Class::Analysis, Route::Analysis))
        );
    }

    #[test]
    fn deadline_pairs_parse_strictly() {
        let parsed = deadlines("read=5, long=7").unwrap();
        assert_eq!(parsed.read, Duration::from_secs(5));
        assert_eq!(parsed.analysis, Deadlines::default().analysis);
        assert_eq!(parsed.long, Duration::from_secs(7));
        assert!(deadlines("fast=1").is_err());
        assert!(deadlines("read=0").is_err());
        assert!(deadlines("read").is_err());
    }
}
