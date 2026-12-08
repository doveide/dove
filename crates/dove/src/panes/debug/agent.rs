//! The agent's `debug` tool in dove: Flock drives the Debug panel's own
//! debugger ([`DebugStore`]), so the user watches the session the agent
//! runs (its breakpoints in the gutter, the execution line, the call stack,
//! variables and console) and can take it over.
//!
//! The tool runs on a tool thread; each backend call is a job for the UI
//! thread, answered over a channel. The store's notifications wake the
//! tool's waits.

use std::{
    path::Path,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use dove_agent::tools::{
    HostTool,
    debug::{self, Breakpoint, DebugBackend, Snapshot, State, Step, Target},
};
use dove_dap::{LaunchConfig, launch, process, protocol::ExceptionBreakpointsFilter, session::Granularity};
use gpui_kit::*;

use super::{
    driver::{self, Driver},
    model::BreakpointSpec,
    store::{self, DebugStore, LineKind, Phase, Status, StepKind},
};

type Job = Box<dyn FnOnce(&mut App) + Send>;

/// The `debug` tool for an agent session (every session drives the one
/// debugger).
pub fn agent_tool(cx: &mut App) -> Arc<dyn HostTool> {
    let backend = match cx.try_global::<BackendGlobal>() {
        Some(global) => global.0.clone(),
        None => {
            let (jobs, queue) = smol::channel::unbounded::<Job>();
            cx.spawn(async move |cx| {
                while let Ok(job) = queue.recv().await {
                    cx.update(|cx| job(cx));
                }
            })
            .detach();
            let backend = Arc::new(StoreBackend {
                jobs,
                changed: Arc::default(),
                observing: AtomicBool::new(false),
                starting: Mutex::default(),
            });
            cx.set_global(BackendGlobal(backend.clone()));
            backend
        }
    };
    debug::debug_tool(backend, true)
}

struct BackendGlobal(Arc<StoreBackend>);

impl Global for BackendGlobal {}

/// Bumped whenever the store notifies.
#[derive(Default)]
struct Changed {
    count: Mutex<u64>,
    signal: Condvar,
}

impl Changed {
    fn bump(&self) {
        *self.count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.signal.notify_all();
    }
}

struct StoreBackend {
    jobs: smol::channel::Sender<Job>,
    changed: Arc<Changed>,
    /// Whether the store's notifications reach `changed` yet.
    observing: AtomicBool,
    /// The agent whose `start` runs: it drives the new session.
    starting: Mutex<Option<Driver>>,
}

impl StoreBackend {
    /// Run `f` on the store, on the UI thread, and wait for it.
    fn with_store<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut DebugStore, &mut Context<DebugStore>) -> R + Send + 'static,
    ) -> Result<R, String> {
        let gone = || "dove is shutting down".to_owned();
        let (reply, result) = mpsc::channel();
        let observe = !self.observing.swap(true, Ordering::Relaxed);
        let changed = self.changed.clone();
        let job: Job = Box::new(move |cx: &mut App| {
            let store = store::store(cx);
            if observe {
                cx.observe(&store, move |_, _| changed.bump()).detach();
            }
            let _ = reply.send(store.update(cx, f));
        });
        self.jobs.try_send(job).map_err(|_| gone())?;
        result.recv().map_err(|_| gone())
    }
}

/// The launch configuration for `target` (`None`: what F5 debugs). Blocking.
fn resolve(target: Target, cwd: &Path) -> Result<Option<LaunchConfig>, String> {
    Ok(Some(match target {
        Target::Default => return Ok(None),
        Target::Config(name) => {
            let configs = launch::load_file(cwd, None)?;
            let names: Vec<String> = configs.iter().map(|config| config.name.clone()).collect();
            configs
                .into_iter()
                .find(|config| config.name.eq_ignore_ascii_case(&name))
                .ok_or_else(|| match names.is_empty() {
                    true => format!("No launch configuration \"{name}\": there is no .dove/launch.json here."),
                    false => format!("No launch configuration \"{name}\"; there are: {}.", names.join(", ")),
                })?
        }
        Target::Program { program, args, cwd, stop_on_entry } => {
            if !program.exists() {
                return Err(format!("{} doesn't exist.", program.display()));
            }
            let mut config = launch::for_program(&program, args, &cwd);
            config.stop_on_entry = stop_on_entry;
            config
        }
        Target::Attach(pid) => {
            let found = process::list().into_iter().find(|process| process.pid == pid);
            launch::attach(&found.ok_or_else(|| format!("No process {pid} to attach to."))?)
        }
    }))
}

fn snapshot_of(store: &DebugStore) -> Snapshot {
    // You took it over: to the agent waiting on it, the session is over.
    if store.driver().is_some_and(|driver| driver.taken) && store.is_active() {
        return Snapshot { state: State::Ended(driver::TAKEN_STATE.to_owned()), stops: store.stops(), session: None };
    }
    let state = match store.phase() {
        Phase::Idle => State::Idle,
        Phase::Preparing => State::Starting("finding what to debug".to_owned()),
        Phase::NeedsAdapter { adapter, how, .. } => State::NeedsAdapter(format!(
            "{} isn't installed: the Debug panel offers to install it ({how}). Ask the user to, then `start` again.",
            adapter.label()
        )),
        Phase::Installing { adapter, .. } => State::Starting(format!("installing {}", adapter.label())),
        Phase::Building { .. } => State::Starting("building".to_owned()),
        Phase::Starting { .. } => State::Starting("starting".to_owned()),
        Phase::Live(live) => match &live.status {
            Status::Running => State::Running,
            Status::Paused { reason, text } => State::Paused {
                thread: live.thread,
                reason: reason.to_string(),
                text: text.as_ref().map(ToString::to_string),
            },
        },
        Phase::Ended { message } => State::Ended(message.to_string()),
    };
    Snapshot {
        state,
        stops: store.stops(),
        session: store.live().and_then(|live| live.session().cloned()),
    }
}

impl DebugBackend for StoreBackend {
    fn start(&self, target: Target, cwd: &Path) -> Result<(), String> {
        let config = resolve(target, cwd)?;
        let driver = self.starting.lock().unwrap_or_else(PoisonError::into_inner).take();
        self.with_store(move |store, cx| {
            if store.is_active() {
                store.stop(cx);
            }
            match config {
                Some(config) => store.launch_config(config, None, cx),
                None => {
                    store.start_or_continue(None, None, cx);
                    if matches!(store.phase(), Phase::Idle | Phase::Ended { .. }) && !store.is_configuring() {
                        return Err("No project is open in dove: give `program` (and `args`), `config` or `pid`.".to_owned());
                    }
                }
            }
            store.set_driver(driver, cx);
            Ok(())
        })?
    }

    fn snapshot(&self) -> Snapshot {
        self.with_store(|store, _| snapshot_of(store)).unwrap_or(Snapshot {
            state: State::Ended("dove is shutting down".to_owned()),
            stops: 0,
            session: None,
        })
    }

    fn wait(&self, timeout: Duration) {
        let count = self.changed.count.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = *count;
        let _ = self.changed.signal.wait_timeout_while(count, timeout, |count| *count == seen);
    }

    fn resume(&self) -> Result<(), String> {
        self.with_store(|store, cx| store.resume(cx))
    }

    fn pause(&self) -> Result<(), String> {
        self.with_store(|store, cx| store.pause(cx))
    }

    fn step(&self, step: Step, thread: Option<i64>, granularity: Granularity) -> Result<(), String> {
        let kind = match step {
            Step::Over => StepKind::Over,
            Step::In => StepKind::In,
            Step::Out => StepKind::Out,
        };
        self.with_store(move |store, cx| {
            if let Some(thread) = thread {
                store.select_thread(thread, cx);
            }
            store.step(kind, granularity, cx);
        })
    }

    fn breakpoints(&self) -> Vec<Breakpoint> {
        self.with_store(|store, _| {
            let mut breakpoints: Vec<Breakpoint> = store
                .breakpoints()
                .iter()
                .map(|spec| {
                    let status = store.status_of(spec);
                    Breakpoint {
                        path: spec.path.clone(),
                        line: spec.line,
                        condition: spec.condition.clone(),
                        hit_condition: spec.hit_condition.clone(),
                        log_message: spec.log_message.clone(),
                        enabled: spec.enabled,
                        verified: status.map(|status| status.verified),
                        message: status.and_then(|status| status.message.as_ref().map(ToString::to_string)),
                    }
                })
                .collect();
            breakpoints.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
            breakpoints
        })
        .unwrap_or_default()
    }

    fn set_breakpoint(&self, breakpoint: Breakpoint) -> Result<(), String> {
        let spec = BreakpointSpec {
            path: breakpoint.path,
            line: breakpoint.line,
            enabled: breakpoint.enabled,
            condition: breakpoint.condition,
            hit_condition: breakpoint.hit_condition,
            log_message: breakpoint.log_message,
        };
        self.with_store(move |store, cx| store.put_breakpoint(spec, cx))
    }

    fn clear_breakpoints(&self, path: Option<&Path>, line: Option<u32>) -> usize {
        let path = path.map(Path::to_path_buf);
        self.with_store(move |store, cx| {
            let Some(path) = path else {
                let count = store.breakpoints().len();
                store.remove_all_breakpoints(cx);
                return count;
            };
            let lines: Vec<u32> = store
                .breakpoints()
                .iter()
                .filter(|spec| super::model::path_key(&spec.path) == super::model::path_key(&path))
                .map(|spec| spec.line)
                .filter(|found| line.is_none_or(|line| line == *found))
                .collect();
            for found in &lines {
                store.remove_breakpoint(&path, *found, cx);
            }
            lines.len()
        })
        .unwrap_or(0)
    }

    fn exception_filters(&self) -> Vec<(ExceptionBreakpointsFilter, bool)> {
        self.with_store(|store, _| store.exception_filters()).unwrap_or_default()
    }

    fn set_exception_filters(&self, filters: &[String]) -> Result<(), String> {
        let filters = filters.to_vec();
        self.with_store(move |store, cx| {
            let known = store.exception_filters();
            if known.is_empty() {
                return Err("dove learns the adapter's exception filters in its first session: `start` one, then set them.".to_owned());
            }
            for (filter, on) in known {
                let wanted = filters.contains(&filter.filter);
                if wanted != on {
                    store.set_exception_filter(&filter.filter, wanted, cx);
                }
            }
            Ok(())
        })?
    }

    fn output(&self, from: u64) -> (Vec<String>, u64) {
        self.with_store(move |store, _| {
            let end = store.console_pushed();
            let first = end - store.console().len() as u64;
            let skip = from.saturating_sub(first) as usize;
            let lines = store
                .console()
                .iter()
                .skip(skip)
                .filter_map(|line| match line.kind {
                    // lldb-dap sends the program's output as its console's
                    // (shown as Info), with dove's own lines.
                    LineKind::Stdout | LineKind::Stderr | LineKind::Info => Some(line.text.to_string()),
                    LineKind::Error => Some(format!("error: {}", line.text)),
                    // The user's own evaluations in the console.
                    LineKind::Input | LineKind::Value(_) => None,
                })
                .collect();
            (lines, end)
        })
        .unwrap_or((Vec::new(), from))
    }

    fn show(&self, thread: i64, frame: usize) {
        let _ = self.with_store(move |store, cx| {
            if store.live().is_some_and(|live| live.thread == Some(thread)) {
                store.select_frame(frame, cx);
            } else {
                store.select_thread(thread, cx);
            }
        });
    }

    fn stop(&self) {
        let _ = self.with_store(|store, cx| store.stop(cx));
    }

    fn drive(&self, op: &str, item_id: &str, agent: Option<&str>) -> Result<(), String> {
        let op = op.to_owned();
        let driver = Driver { item_id: item_id.to_owned(), agent: agent.map(str::to_owned), taken: false };
        let starting = self.with_store(move |store, cx| driver::drive(store, &op, driver, cx))??;
        *self.starting.lock().unwrap_or_else(PoisonError::into_inner) = starting;
        Ok(())
    }
}
