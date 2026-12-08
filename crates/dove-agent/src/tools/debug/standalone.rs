//! The `debug` tool's own session, outside dove (the `flock` CLI): it
//! starts the adapter, keeps the breakpoints and exception filters, and
//! reads the session's events on a thread of its own.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use dove_dap::{
    Session, SessionEvent, install, launch,
    process,
    protocol::{ExceptionBreakpointsFilter, SourceBreakpoint},
    session::{Granularity, StartOptions},
};

use super::backend::{Breakpoint, DebugBackend, Snapshot, State, Step, Target};

/// Output lines kept.
const MAX_OUTPUT: usize = 5000;

#[derive(Default)]
pub struct Standalone {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    changed: Condvar,
}

struct Inner {
    state: State,
    stops: u64,
    session: Option<Arc<Session>>,
    /// Bumped per session: a finished session's pump stops writing.
    generation: u64,
    breakpoints: Vec<Breakpoint>,
    /// The adapter's breakpoint ids, parallel to `breakpoints` of a file
    /// as last set (for `breakpoint` events).
    ids: Vec<(i64, PathBuf, u32)>,
    /// The filters asked for; `None`: the adapter's defaults.
    filters: Option<Vec<String>>,
    available: Vec<ExceptionBreakpointsFilter>,
    output: VecDeque<String>,
    /// Lines dropped from the front of `output`.
    dropped: u64,
    /// Output after the last newline (adapters split lines across events).
    partial: String,
    exit_code: Option<i64>,
}

impl Default for Inner {
    fn default() -> Self {
        Inner {
            state: State::Idle,
            stops: 0,
            session: None,
            generation: 0,
            breakpoints: Vec::new(),
            ids: Vec::new(),
            filters: None,
            available: Vec::new(),
            output: VecDeque::new(),
            dropped: 0,
            partial: String::new(),
            exit_code: None,
        }
    }
}

impl Inner {
    fn push(&mut self, line: String) {
        if self.output.len() == MAX_OUTPUT {
            self.output.pop_front();
            self.dropped += 1;
        }
        self.output.push_back(line);
    }

    /// Add output text, line by line; the end without a newline waits for
    /// the rest.
    fn push_text(&mut self, text: &str) {
        self.partial.push_str(text);
        while let Some(end) = self.partial.find('\n') {
            let line = self.partial[..end].trim_end_matches('\r').to_owned();
            self.partial.drain(..=end);
            self.push(line);
        }
    }

    /// Show the unfinished line too (the program stopped or ended).
    fn flush_partial(&mut self) {
        if !self.partial.is_empty() {
            let line = std::mem::take(&mut self.partial);
            self.push(line.trim_end_matches('\r').to_owned());
        }
    }

    fn source_breakpoints(&self, path: &Path) -> Vec<SourceBreakpoint> {
        let mut found: Vec<&Breakpoint> = self
            .breakpoints
            .iter()
            .filter(|breakpoint| breakpoint.enabled && same_file(&breakpoint.path, path))
            .collect();
        found.sort_by_key(|breakpoint| breakpoint.line);
        found.into_iter().map(source_breakpoint).collect()
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();
        for breakpoint in &self.breakpoints {
            if !files.iter().any(|file| same_file(file, &breakpoint.path)) {
                files.push(breakpoint.path.clone());
            }
        }
        files
    }

    /// Record what the adapter made of `path`'s breakpoints (`set`, in the
    /// order [`Inner::source_breakpoints`] asked).
    fn apply(&mut self, path: &Path, requested: &[SourceBreakpoint], set: &[dove_dap::protocol::Breakpoint]) {
        self.ids.retain(|(_, file, _)| !same_file(file, path));
        for (asked, got) in requested.iter().zip(set) {
            if let Some(breakpoint) = self
                .breakpoints
                .iter_mut()
                .find(|breakpoint| breakpoint.line == asked.line && same_file(&breakpoint.path, path))
            {
                breakpoint.verified = Some(got.verified);
                breakpoint.message = got.message.clone();
            }
            if let Some(id) = got.id {
                self.ids.push((id, path.to_path_buf(), asked.line));
            }
        }
    }
}

fn source_breakpoint(breakpoint: &Breakpoint) -> SourceBreakpoint {
    SourceBreakpoint {
        line: breakpoint.line,
        column: None,
        condition: breakpoint.condition.clone(),
        hit_condition: breakpoint.hit_condition.clone(),
        log_message: breakpoint.log_message.clone(),
    }
}

/// Whether two paths name one file (adapters change slashes and case).
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

fn key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    dove_os::paths::path_key(Path::new(text)).to_string_lossy().into_owned()
}

impl Standalone {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn session(&self) -> Result<Arc<Session>, String> {
        self.lock().session.clone().ok_or_else(|| "No debug session runs: `start` one.".to_owned())
    }

    fn paused_thread(&self) -> Option<i64> {
        match &self.lock().state {
            State::Paused { thread, .. } => *thread,
            _ => None,
        }
    }

    /// Mark the program running (a request that resumes it was sent).
    fn resumed(&self) {
        let mut inner = self.lock();
        if matches!(inner.state, State::Paused { .. }) {
            inner.state = State::Running;
        }
        drop(inner);
        self.shared.changed.notify_all();
    }

    /// Send `path`'s breakpoints to the session, when there is one.
    fn sync_file(&self, path: &Path) -> Result<(), String> {
        let (session, requested) = {
            let inner = self.lock();
            let Some(session) = inner.session.clone() else { return Ok(()) };
            (session, inner.source_breakpoints(path))
        };
        let set = smol::block_on(session.set_breakpoints(path, &requested)).map_err(|err| err.to_string())?;
        self.lock().apply(path, &requested, &set);
        Ok(())
    }
}

/// The configuration for `target`.
fn resolve(target: Target, cwd: &Path) -> Result<dove_dap::LaunchConfig, String> {
    Ok(match target {
        Target::Default => launch::load_file(cwd, None)?.into_iter().next().ok_or_else(|| {
            "There is no .dove/launch.json (or .vscode/launch.json) here: give `program` (and `args`), or `pid`.".to_owned()
        })?,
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
    })
}

impl DebugBackend for Standalone {
    fn start(&self, target: Target, cwd: &Path) -> Result<(), String> {
        self.stop();
        let mut config = resolve(target, cwd)?;
        let command = launch::find_adapter(&mut config).map_err(|adapter| {
            format!(
                "Debugging {} needs {}, which isn't installed. Install it: {}",
                config.name,
                adapter.label(),
                install::describe(adapter)
            )
        })?;
        let (options, generation) = {
            let mut inner = self.lock();
            inner.generation += 1;
            inner.state = State::Starting("starting".to_owned());
            inner.exit_code = None;
            for breakpoint in &mut inner.breakpoints {
                breakpoint.verified = None;
                breakpoint.message = None;
            }
            let options = StartOptions {
                breakpoints: inner
                    .files()
                    .into_iter()
                    .map(|file| {
                        let breakpoints = inner.source_breakpoints(&file);
                        (file, breakpoints)
                    })
                    .filter(|(_, breakpoints)| !breakpoints.is_empty())
                    .collect(),
                function_breakpoints: Vec::new(),
                exception_filters: inner.filters.clone(),
            };
            (options, inner.generation)
        };
        self.shared.changed.notify_all();
        let started = match smol::block_on(Session::start(&command, config, &options)) {
            Ok(started) => started,
            Err(err) => {
                let message = format!("Could not start debugging: {err}");
                self.lock().state = State::Ended(message.clone());
                self.shared.changed.notify_all();
                return Err(message);
            }
        };
        let session = Arc::new(started.session);
        {
            let mut inner = self.lock();
            for ((path, set), (_, requested)) in started.breakpoints.iter().zip(&options.breakpoints) {
                inner.apply(path, requested, set);
            }
            inner.available = session.capabilities().exception_breakpoint_filters.clone();
            inner.session = Some(session.clone());
            if matches!(inner.state, State::Starting(_)) {
                inner.state = State::Running;
            }
        }
        self.shared.changed.notify_all();
        let shared = self.shared.clone();
        std::thread::Builder::new()
            .name("flock-debug-events".into())
            .spawn(move || pump(&shared, &session, generation))
            .map_err(|err| format!("Could not read the session's events: {err}"))?;
        Ok(())
    }

    fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        Snapshot {
            state: inner.state.clone(),
            stops: inner.stops,
            session: inner.session.clone(),
        }
    }

    fn wait(&self, timeout: Duration) {
        let inner = self.lock();
        let _ = self.shared.changed.wait_timeout(inner, timeout);
    }

    fn resume(&self) -> Result<(), String> {
        let session = self.session()?;
        let thread = self.paused_thread().unwrap_or(0);
        smol::block_on(session.resume(thread)).map_err(|err| err.to_string())?;
        self.resumed();
        Ok(())
    }

    fn pause(&self) -> Result<(), String> {
        let session = self.session()?;
        let thread = match self.paused_thread() {
            Some(thread) => thread,
            None => smol::block_on(session.threads())
                .map_err(|err| err.to_string())?
                .first()
                .map_or(0, |thread| thread.id),
        };
        smol::block_on(session.pause(thread)).map_err(|err| err.to_string())
    }

    fn step(&self, step: Step, thread: Option<i64>, granularity: Granularity) -> Result<(), String> {
        let session = self.session()?;
        let thread = thread.or_else(|| self.paused_thread()).unwrap_or(0);
        let sent = match step {
            Step::Over => smol::block_on(session.step_over(thread, granularity)),
            Step::In => smol::block_on(session.step_in(thread, granularity)),
            Step::Out => smol::block_on(session.step_out(thread)),
        };
        sent.map_err(|err| err.to_string())?;
        self.resumed();
        Ok(())
    }

    fn breakpoints(&self) -> Vec<Breakpoint> {
        let mut breakpoints = self.lock().breakpoints.clone();
        breakpoints.sort_by(|a, b| key(&a.path).cmp(&key(&b.path)).then(a.line.cmp(&b.line)));
        breakpoints
    }

    fn set_breakpoint(&self, breakpoint: Breakpoint) -> Result<(), String> {
        let path = breakpoint.path.clone();
        {
            let mut inner = self.lock();
            inner
                .breakpoints
                .retain(|existing| !(existing.line == breakpoint.line && same_file(&existing.path, &breakpoint.path)));
            inner.breakpoints.push(breakpoint);
        }
        self.sync_file(&path)
    }

    fn clear_breakpoints(&self, path: Option<&Path>, line: Option<u32>) -> usize {
        let (files, removed) = {
            let mut inner = self.lock();
            let files = inner.files();
            let before = inner.breakpoints.len();
            inner.breakpoints.retain(|breakpoint| match path {
                None => false,
                Some(path) => !same_file(&breakpoint.path, path) || line.is_some_and(|line| breakpoint.line != line),
            });
            let removed = before - inner.breakpoints.len();
            if removed == 0 {
                return 0;
            }
            (files, removed)
        };
        for file in files.iter().filter(|file| path.is_none_or(|path| same_file(file, path))) {
            let _ = self.sync_file(file);
        }
        removed
    }

    fn exception_filters(&self) -> Vec<(ExceptionBreakpointsFilter, bool)> {
        let inner = self.lock();
        inner
            .available
            .iter()
            .map(|filter| {
                let on = match &inner.filters {
                    Some(filters) => filters.contains(&filter.filter),
                    None => filter.default,
                };
                (filter.clone(), on)
            })
            .collect()
    }

    fn set_exception_filters(&self, filters: &[String]) -> Result<(), String> {
        let session = {
            let mut inner = self.lock();
            inner.filters = Some(filters.to_vec());
            inner.session.clone()
        };
        match session {
            Some(session) => smol::block_on(session.set_exception_breakpoints(filters)).map_err(|err| err.to_string()),
            None => Ok(()),
        }
    }

    fn output(&self, from: u64) -> (Vec<String>, u64) {
        let inner = self.lock();
        let end = inner.dropped + inner.output.len() as u64;
        let skip = from.saturating_sub(inner.dropped) as usize;
        (inner.output.iter().skip(skip).cloned().collect(), end)
    }

    fn stop(&self) {
        let session = {
            let mut inner = self.lock();
            inner.generation += 1;
            let session = inner.session.take();
            if session.is_some() || matches!(inner.state, State::Starting(_)) {
                inner.state = State::Ended("Stopped debugging".to_owned());
            }
            session
        };
        if let Some(session) = session {
            smol::block_on(session.stop());
        }
        self.shared.changed.notify_all();
    }
}

/// Apply `session`'s events until it ends or another session replaces it.
fn pump(shared: &Shared, session: &Arc<Session>, generation: u64) {
    let events = session.events();
    while let Ok(event) = smol::block_on(events.recv()) {
        let event = SessionEvent::from_client(event);
        let mut inner = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.generation != generation {
            return;
        }
        let mut end = false;
        match event {
            SessionEvent::Stopped(stopped) => {
                inner.stops += 1;
                inner.flush_partial();
                inner.state = State::Paused {
                    thread: stopped.thread_id,
                    reason: stopped.reason,
                    text: stopped.text.or(stopped.description),
                };
            }
            SessionEvent::Continued(continued) => {
                let all = continued.all_threads_continued.unwrap_or(true);
                let ours = matches!(inner.state, State::Paused { thread: Some(thread), .. } if thread == continued.thread_id);
                if all || ours {
                    inner.state = State::Running;
                }
            }
            SessionEvent::Output(output) => {
                // lldb-dap sends the program's output as `console` too.
                if output.category.as_deref() != Some("telemetry") {
                    inner.push_text(&output.output);
                }
            }
            // Delve and CodeLLDB run the program with their own stdio.
            SessionEvent::Log(line) if !line.starts_with("DAP server listening at") => inner.push(line),
            SessionEvent::Breakpoint(event) => {
                let breakpoint = event.breakpoint;
                let place = breakpoint
                    .id
                    .and_then(|id| inner.ids.iter().find(|(known, _, _)| *known == id))
                    .map(|(_, path, line)| (path.clone(), *line));
                if let Some((path, line)) = place
                    && let Some(found) = inner
                        .breakpoints
                        .iter_mut()
                        .find(|existing| existing.line == line && same_file(&existing.path, &path))
                {
                    found.verified = Some(breakpoint.verified);
                    found.message = breakpoint.message;
                }
            }
            SessionEvent::Exited(exited) => {
                inner.exit_code = Some(exited.exit_code);
                inner.flush_partial();
                inner.push(format!("The program exited with code {}", exited.exit_code));
            }
            SessionEvent::Terminated(_) | SessionEvent::Closed(_) => end = true,
            SessionEvent::StartDebugging { request, .. } => {
                let _ = session.respond(&request, false);
                inner.push("[the adapter asked for a child session, which only dove's Debug panel runs]".to_owned());
            }
            SessionEvent::Request(request) => {
                let _ = session.respond(&request, false);
            }
            _ => {}
        }
        if end {
            inner.flush_partial();
            inner.state = State::Ended(match inner.exit_code {
                Some(code) => format!("The program exited with code {code}"),
                None => "The debug session ended".to_owned(),
            });
            inner.session = None;
            inner.generation += 1;
        }
        drop(inner);
        shared.changed.notify_all();
        if end {
            smol::block_on(session.stop());
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_lines_split_across_events_are_joined() {
        let mut inner = Inner::default();
        // lldb-dap sends a stderr line's first letter on its own.
        for text in ["hello out\n", "h", "ello err\r\n", "Enter a number: "] {
            inner.push_text(text);
        }
        assert_eq!(inner.output, ["hello out", "hello err"]);
        inner.flush_partial();
        assert_eq!(inner.output, ["hello out", "hello err", "Enter a number: "]);
        let tool = Standalone::new();
        *tool.lock() = inner;
        assert_eq!(tool.output(1), (vec!["hello err".to_owned(), "Enter a number: ".to_owned()], 3));
    }

    #[test]
    fn breakpoints_replace_the_one_on_their_line() {
        let tool = Standalone::new();
        let at = |line, condition: Option<&str>| Breakpoint {
            path: PathBuf::from("C:/x/main.cpp"),
            line,
            condition: condition.map(str::to_owned),
            enabled: true,
            ..Breakpoint::default()
        };
        tool.set_breakpoint(at(4, None)).unwrap();
        tool.set_breakpoint(at(9, None)).unwrap();
        tool.set_breakpoint(at(4, Some("i == 2"))).unwrap();
        let set = tool.breakpoints();
        assert_eq!(set.len(), 2);
        assert_eq!(set[0].condition.as_deref(), Some("i == 2"));
        assert_eq!(tool.clear_breakpoints(Some(Path::new("C:\\X\\MAIN.CPP")), Some(9)), usize::from(dove_os::paths::CASE_INSENSITIVE));
        assert_eq!(tool.clear_breakpoints(None, None), if dove_os::paths::CASE_INSENSITIVE { 1 } else { 2 });
        assert!(tool.breakpoints().is_empty());
    }
}
