//! A debug session: DAP's handshake and the requests a debugger UI makes.
//!
//! The handshake ([`Session::start`]) runs the order every adapter accepts:
//! `initialize`; `launch` or `attach` sent but not awaited (debugpy answers
//! it only after `configurationDone`, Delve only once the program is built);
//! the `initialized` event; the breakpoints, function and exception
//! breakpoints; `configurationDone`; then the `launch` response. Events
//! keep arriving through [`Session::events`] the whole time, in order; the
//! UI reads them and asks for threads, stacks, scopes and variables as it
//! shows them (variables are read lazily, one reference at a time).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde_json::{Value, json};
use smol::channel::Receiver;

use crate::{
    adapter::{AdapterCommand, AdapterId},
    client::{Client, ClientError, ClientEvent, REQUEST_TIMEOUT},
    launch::{LaunchConfig, RequestKind},
    protocol::{
        Breakpoint, Capabilities, DataBreakpoint, DataBreakpointInfo, EvaluateResponse, ExceptionInfoResponse,
        FunctionBreakpoint, Scope, SetVariableResponse, Source, SourceBreakpoint, StackFrame, StartDebuggingArguments,
        Thread, Variable,
        parse_body,
    },
};

/// How long `launch` may take: Delve builds the program first, and a large
/// native program loads its symbols.
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(300);

/// What the handshake sets up besides the program.
#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    /// Source breakpoints by file (absolute paths).
    pub breakpoints: Vec<(PathBuf, Vec<SourceBreakpoint>)>,
    pub function_breakpoints: Vec<FunctionBreakpoint>,
    /// The exception filters to turn on; `None` takes the adapter's
    /// defaults.
    pub exception_filters: Option<Vec<String>>,
}

/// A started session and the breakpoints the adapter set (same order as
/// [`StartOptions::breakpoints`]).
pub struct Started {
    pub session: Session,
    pub breakpoints: Vec<(PathBuf, Vec<Breakpoint>)>,
}

/// What a session's events mean for the UI, decoded from
/// [`ClientEvent`]s by [`SessionEvent::from_client`].
#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    Initialized,
    Stopped(crate::protocol::StoppedEvent),
    Continued(crate::protocol::ContinuedEvent),
    Thread(crate::protocol::ThreadEvent),
    Output(crate::protocol::OutputEvent),
    Breakpoint(crate::protocol::BreakpointEvent),
    Exited(crate::protocol::ExitedEvent),
    Terminated(crate::protocol::TerminatedEvent),
    Process(crate::protocol::ProcessEvent),
    /// The adapter's capabilities changed (`capabilities` event).
    Capabilities(Capabilities),
    /// Values on screen are stale (`invalidated`): read them again.
    Invalidated,
    /// js-debug asks for a child session: answer `request` with
    /// [`Session::respond`], then start it with [`Session::start_child`].
    StartDebugging {
        request: crate::protocol::Request,
        arguments: StartDebuggingArguments,
    },
    /// Another reverse request (`runInTerminal`, which dove does not offer):
    /// answer it with [`Session::respond`] so the adapter does not wait.
    Request(crate::protocol::Request),
    /// A line the adapter process logged.
    Log(String),
    /// The connection ended; `Some` with the reason when it broke.
    Closed(Option<String>),
    /// Anything else (`module`, `loadedSource`, `progressStart`, ...).
    Other(String),
}

impl SessionEvent {
    pub fn from_client(event: ClientEvent) -> SessionEvent {
        match event {
            ClientEvent::Event(event) => match event.event.as_str() {
                "initialized" => SessionEvent::Initialized,
                "stopped" => SessionEvent::Stopped(parse_body(&event.body)),
                "continued" => SessionEvent::Continued(parse_body(&event.body)),
                "thread" => SessionEvent::Thread(parse_body(&event.body)),
                "output" => SessionEvent::Output(parse_body(&event.body)),
                "breakpoint" => SessionEvent::Breakpoint(parse_body(&event.body)),
                "exited" => SessionEvent::Exited(parse_body(&event.body)),
                "terminated" => SessionEvent::Terminated(parse_body(&event.body)),
                "process" => SessionEvent::Process(parse_body(&event.body)),
                "capabilities" => SessionEvent::Capabilities(
                    event
                        .body
                        .get("capabilities")
                        .map(parse_body)
                        .unwrap_or_default(),
                ),
                "invalidated" => SessionEvent::Invalidated,
                _ => SessionEvent::Other(event.event),
            },
            ClientEvent::Request(request) if request.command == "startDebugging" => SessionEvent::StartDebugging {
                arguments: parse_body(&request.arguments),
                request,
            },
            ClientEvent::Request(request) => SessionEvent::Request(request),
            ClientEvent::Log(line) => SessionEvent::Log(line),
            ClientEvent::Closed(reason) => SessionEvent::Closed(reason),
        }
    }
}

/// A running debug session.
pub struct Session {
    client: Arc<Client>,
    capabilities: Capabilities,
    config: LaunchConfig,
    events: Receiver<ClientEvent>,
}

/// The `initialize` request's arguments.
fn initialize_arguments(adapter: AdapterId) -> Value {
    let adapter_id = match adapter {
        AdapterId::LldbDap => "lldb-dap",
        AdapterId::CodeLldb => "lldb",
        AdapterId::Delve => "go",
        AdapterId::Debugpy => "debugpy",
        AdapterId::JsDebug => "pwa-node",
        AdapterId::Netcoredbg => "coreclr",
    };
    json!({
        "clientID": "dove",
        "clientName": "dove",
        "adapterID": adapter_id,
        "locale": "en-US",
        "linesStartAt1": true,
        "columnsStartAt1": true,
        "pathFormat": "path",
        "supportsVariableType": true,
        "supportsVariablePaging": false,
        "supportsRunInTerminalRequest": false,
        "supportsMemoryReferences": false,
        "supportsProgressReporting": false,
        "supportsInvalidatedEvent": true,
        "supportsStartDebuggingRequest": adapter == AdapterId::JsDebug,
        "supportsArgsCanBeInterpretedByShell": false,
    })
}

impl Session {
    /// Start `command`'s adapter and debug `config` with it. Starting the
    /// adapter blocks (a TCP adapter is waited for), so call this off the
    /// UI thread.
    pub async fn start(command: &AdapterCommand, config: LaunchConfig, options: &StartOptions) -> Result<Started, ClientError> {
        let client = Arc::new(Client::start(command, config.cwd.as_deref())?);
        let mut config = config;
        config.lldb_vscode = crate::launch::is_lldb_vscode(&command.program);
        let arguments = config.arguments();
        let request = match config.request {
            RequestKind::Launch => "launch",
            RequestKind::Attach => "attach",
        };
        Self::handshake(client, config, request, arguments, options).await
    }

    /// A child session js-debug asked for (`startDebugging`): a new
    /// connection to the same adapter, launched or attached with the
    /// configuration it gave.
    pub async fn start_child(&self, arguments: StartDebuggingArguments, options: &StartOptions) -> Result<Started, ClientError> {
        let address = self
            .client
            .address()
            .ok_or_else(|| ClientError::Io("this adapter cannot start child sessions".into()))?;
        let adapter = self.client.adapter();
        let client = Arc::new(smol::unblock(move || Client::connect(adapter, address)).await?);
        let request = if arguments.request == "attach" { "attach" } else { "launch" };
        let mut config = self.config.clone();
        config.name = arguments
            .configuration
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or(config.name);
        Self::handshake(client, config, request, arguments.configuration, options).await
    }

    async fn handshake(
        client: Arc<Client>,
        config: LaunchConfig,
        request: &str,
        arguments: Value,
        options: &StartOptions,
    ) -> Result<Started, ClientError> {
        let events = client.events();
        let capabilities: Capabilities = parse_body(&client.request("initialize", initialize_arguments(client.adapter())).await?);
        let launch = client.send(request, arguments)?;
        let mut launch = Box::pin(launch.wait(LAUNCH_TIMEOUT));
        enum First {
            Initialized(Result<(), ClientError>),
            Launched(Result<Value, ClientError>),
        }
        // `initialized` comes before or after the launch response depending
        // on the adapter; a failed launch never sends it.
        let first = smol::future::or(
            async { First::Initialized(client.initialized(LAUNCH_TIMEOUT).await) },
            async { First::Launched(launch.as_mut().await) },
        )
        .await;
        let launched = match first {
            First::Initialized(result) => {
                result?;
                None
            }
            First::Launched(result) => {
                result?;
                client.initialized(LAUNCH_TIMEOUT).await?;
                Some(())
            }
        };
        let session = Session {
            client,
            capabilities,
            config,
            events,
        };
        let mut breakpoints = Vec::with_capacity(options.breakpoints.len());
        for (path, lines) in &options.breakpoints {
            let set = match session.set_breakpoints(path, lines).await {
                Ok(set) => set,
                Err(err) => lines
                    .iter()
                    .map(|line| Breakpoint {
                        verified: false,
                        message: Some(err.to_string()),
                        line: Some(line.line),
                        ..Breakpoint::default()
                    })
                    .collect(),
            };
            breakpoints.push((path.clone(), set));
        }
        if !options.function_breakpoints.is_empty() && session.capabilities.supports_function_breakpoints {
            let _ = session.set_function_breakpoints(&options.function_breakpoints).await;
        }
        if !session.capabilities.exception_breakpoint_filters.is_empty() {
            let filters = match &options.exception_filters {
                Some(filters) => filters.clone(),
                None => session.default_exception_filters(),
            };
            let _ = session.set_exception_breakpoints(&filters).await;
        }
        if session.capabilities.supports_configuration_done_request {
            session.client.request("configurationDone", json!({})).await?;
        }
        if launched.is_none() {
            launch.await?;
        }
        Ok(Started { session, breakpoints })
    }

    pub fn adapter(&self) -> AdapterId {
        self.client.adapter()
    }

    pub fn config(&self) -> &LaunchConfig {
        &self.config
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// Apply a `capabilities` event.
    pub fn update_capabilities(&mut self, capabilities: Capabilities) {
        // The event carries only what changed; anything it sets is on.
        let mut current = serde_json::to_value(&self.capabilities).unwrap_or_default();
        if let (Some(current), Ok(Value::Object(changed))) = (current.as_object_mut(), serde_json::to_value(&capabilities)) {
            for (key, value) in changed {
                if value != Value::Bool(false) && value != json!([]) {
                    current.insert(key, value);
                }
            }
        }
        self.capabilities = parse_body(&current);
    }

    /// Everything the adapter sends, in order. Decode with
    /// [`SessionEvent::from_client`].
    pub fn events(&self) -> Receiver<ClientEvent> {
        self.events.clone()
    }

    /// Answer a reverse request (`startDebugging` gets a success reply
    /// before its child session starts).
    pub fn respond(&self, request: &crate::protocol::Request, success: bool) -> Result<(), ClientError> {
        self.client.respond(request, success, Value::Null, None)
    }

    pub fn is_running(&self) -> bool {
        self.client.is_running()
    }

    /// The exception filters the adapter turns on by default.
    pub fn default_exception_filters(&self) -> Vec<String> {
        self.capabilities
            .exception_breakpoint_filters
            .iter()
            .filter(|filter| filter.default)
            .map(|filter| filter.filter.clone())
            .collect()
    }

    /// Set the breakpoints of `path` (replacing its previous ones).
    pub async fn set_breakpoints(&self, path: &Path, breakpoints: &[SourceBreakpoint]) -> Result<Vec<Breakpoint>, ClientError> {
        let breakpoints: Vec<SourceBreakpoint> = breakpoints
            .iter()
            .map(|breakpoint| SourceBreakpoint {
                condition: breakpoint
                    .condition
                    .clone()
                    .filter(|_| self.capabilities.supports_conditional_breakpoints),
                hit_condition: breakpoint
                    .hit_condition
                    .clone()
                    .filter(|_| self.capabilities.supports_hit_conditional_breakpoints),
                log_message: breakpoint.log_message.clone().filter(|_| self.capabilities.supports_log_points),
                ..breakpoint.clone()
            })
            .collect();
        let body = self
            .client
            .request(
                "setBreakpoints",
                json!({
                    "source": {
                        "name": path.file_name().map(|name| name.to_string_lossy()),
                        "path": path,
                    },
                    "breakpoints": breakpoints,
                    "lines": breakpoints.iter().map(|breakpoint| breakpoint.line).collect::<Vec<_>>(),
                    "sourceModified": false,
                }),
            )
            .await?;
        Ok(parse_list(&body, "breakpoints"))
    }

    pub async fn set_function_breakpoints(&self, breakpoints: &[FunctionBreakpoint]) -> Result<Vec<Breakpoint>, ClientError> {
        let body = self
            .client
            .request("setFunctionBreakpoints", json!({ "breakpoints": breakpoints }))
            .await?;
        Ok(parse_list(&body, "breakpoints"))
    }

    pub async fn set_exception_breakpoints(&self, filters: &[String]) -> Result<(), ClientError> {
        self.client
            .request("setExceptionBreakpoints", json!({ "filters": filters }))
            .await
            .map(drop)
    }

    /// Whether the adapter can stop when a value changes (data
    /// breakpoints).
    pub fn supports_data_breakpoints(&self) -> bool {
        self.capabilities.supports_data_breakpoints
    }

    /// Ask whether variable `name` (a child of `reference`, or an
    /// expression in `frame` when `reference` is 0) can be watched for
    /// changes, and its data id.
    pub async fn data_breakpoint_info(&self, reference: i64, name: &str, frame: Option<i64>) -> Result<DataBreakpointInfo, ClientError> {
        let mut arguments = json!({ "name": name });
        if reference > 0 {
            arguments["variablesReference"] = json!(reference);
        }
        if let Some(frame) = frame {
            arguments["frameId"] = json!(frame);
        }
        Ok(parse_body(&self.client.request("dataBreakpointInfo", arguments).await?))
    }

    /// Set the data breakpoints (replacing the previous ones).
    pub async fn set_data_breakpoints(&self, breakpoints: &[DataBreakpoint]) -> Result<Vec<Breakpoint>, ClientError> {
        let body = self
            .client
            .request("setDataBreakpoints", json!({ "breakpoints": breakpoints }))
            .await?;
        Ok(parse_list(&body, "breakpoints"))
    }

    pub async fn threads(&self) -> Result<Vec<Thread>, ClientError> {
        Ok(parse_list(&self.client.request("threads", json!({})).await?, "threads"))
    }

    /// The top `levels` frames of `thread` (0: all) and how many there
    /// are in all, when the adapter says.
    pub async fn stack_trace(&self, thread: i64, levels: u32) -> Result<(Vec<StackFrame>, Option<u32>), ClientError> {
        let body = self
            .client
            .request(
                "stackTrace",
                json!({ "threadId": thread, "startFrame": 0, "levels": levels }),
            )
            .await?;
        let total = body.get("totalFrames").and_then(Value::as_u64).map(|n| n as u32);
        Ok((parse_list(&body, "stackFrames"), total))
    }

    pub async fn scopes(&self, frame: i64) -> Result<Vec<Scope>, ClientError> {
        Ok(parse_list(
            &self.client.request("scopes", json!({ "frameId": frame })).await?,
            "scopes",
        ))
    }

    /// The children of a variables reference.
    pub async fn variables(&self, reference: i64) -> Result<Vec<Variable>, ClientError> {
        Ok(parse_list(
            &self
                .client
                .request("variables", json!({ "variablesReference": reference }))
                .await?,
            "variables",
        ))
    }

    /// Evaluate `expression` in `frame` (the top frame when `None`).
    /// `context`: `watch`, `repl`, `hover` or `clipboard`. A failure says
    /// the adapter's error without lldb's notes (see [`expression_error`]).
    pub async fn evaluate(&self, expression: &str, frame: Option<i64>, context: &str) -> Result<EvaluateResponse, ClientError> {
        let mut arguments = json!({ "expression": expression, "context": context });
        if let Some(frame) = frame {
            arguments["frameId"] = json!(frame);
        }
        match self.client.request("evaluate", arguments).await {
            Ok(body) => Ok(parse_body(&body)),
            Err(ClientError::Failed { command, message }) => Err(ClientError::Failed {
                command,
                message: expression_error(&message),
            }),
            Err(err) => Err(err),
        }
    }

    pub async fn set_variable(&self, reference: i64, name: &str, value: &str) -> Result<SetVariableResponse, ClientError> {
        Ok(parse_body(
            &self
                .client
                .request(
                    "setVariable",
                    json!({ "variablesReference": reference, "name": name, "value": value }),
                )
                .await?,
        ))
    }

    /// Resume `thread`. Returns whether every thread resumed (the adapter's
    /// `allThreadsContinued`, which defaults to yes).
    pub async fn resume(&self, thread: i64) -> Result<bool, ClientError> {
        let body = self.client.request("continue", json!({ "threadId": thread })).await?;
        Ok(body.get("allThreadsContinued").and_then(Value::as_bool).unwrap_or(true))
    }

    /// Step over one line, or one instruction.
    pub async fn step_over(&self, thread: i64, granularity: Granularity) -> Result<(), ClientError> {
        self.client
            .request("next", self.step_arguments(thread, granularity))
            .await
            .map(drop)
    }

    pub async fn step_in(&self, thread: i64, granularity: Granularity) -> Result<(), ClientError> {
        self.client
            .request("stepIn", self.step_arguments(thread, granularity))
            .await
            .map(drop)
    }

    pub async fn step_out(&self, thread: i64) -> Result<(), ClientError> {
        self.client
            .request("stepOut", self.step_arguments(thread, Granularity::Line))
            .await
            .map(drop)
    }

    fn step_arguments(&self, thread: i64, granularity: Granularity) -> Value {
        let mut arguments = json!({ "threadId": thread });
        if self.capabilities.supports_stepping_granularity {
            arguments["granularity"] = json!(match granularity {
                Granularity::Line => "line",
                Granularity::Instruction => "instruction",
            });
        }
        arguments
    }

    pub async fn pause(&self, thread: i64) -> Result<(), ClientError> {
        self.client.request("pause", json!({ "threadId": thread })).await.map(drop)
    }

    /// Why `thread` stopped on an exception.
    pub async fn exception_info(&self, thread: i64) -> Result<ExceptionInfoResponse, ClientError> {
        Ok(parse_body(
            &self.client.request("exceptionInfo", json!({ "threadId": thread })).await?,
        ))
    }

    /// The text of a source that has no file (`sourceReference`).
    pub async fn source(&self, source: &Source) -> Result<String, ClientError> {
        let body = self
            .client
            .request(
                "source",
                json!({ "source": source, "sourceReference": source.source_reference.unwrap_or(0) }),
            )
            .await?;
        Ok(body.get("content").and_then(Value::as_str).unwrap_or_default().to_owned())
    }

    /// Whether the adapter restarts the program itself (`restart`); else
    /// the UI stops the session and starts a new one.
    pub fn can_restart(&self) -> bool {
        self.capabilities.supports_restart_request
    }

    pub async fn restart(&self) -> Result<(), ClientError> {
        self.client
            .send("restart", json!({ "arguments": self.config.arguments() }))?
            .wait(LAUNCH_TIMEOUT)
            .await
            .map(drop)
    }

    /// End the session: ask the program to end (`terminate`, when the
    /// adapter has it, lets it clean up), then disconnect, killing what dove
    /// launched (an attached process keeps running), then stop the adapter.
    pub async fn stop(&self) {
        let launched = self.config.request == RequestKind::Launch;
        if launched
            && self.capabilities.supports_terminate_request
            && let Ok(pending) = self.client.send("terminate", json!({}))
        {
            let _ = pending.wait(Duration::from_secs(2)).await;
        }
        if let Ok(pending) = self
            .client
            .send("disconnect", json!({ "terminateDebuggee": launched, "restart": false }))
        {
            let _ = pending.wait(Duration::from_secs(5)).await;
        }
        self.client.kill();
    }

    /// Kill the adapter without asking (it stopped answering).
    pub fn kill(&self) {
        self.client.kill();
    }

    /// The request timeout that applies to plain requests.
    pub fn request_timeout(&self) -> Duration {
        REQUEST_TIMEOUT
    }
}

/// How far a step goes: a source line, or one instruction (in code shown as
/// its disassembly, where lines are instructions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granularity {
    Line,
    Instruction,
}

/// An expression's error as the user reads it: lldb starts its errors with
/// a note on the language it fell back to ("Falling back to default
/// language. Ran expression as 'Objective C++'.") and the place in its own
/// copy of the expression (`error: <user expression 0>:1:1: `), and ends
/// them with that copy and a caret under it; what is left is the error
/// ("use of undeclared identifier 'i'"). Other adapters' errors pass as
/// they are.
pub fn expression_error(message: &str) -> String {
    let lines: Vec<&str> = message.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).collect();
    // What comes before lldb's first `error:` line is its notes.
    let first_error = lines.iter().position(|line| line.starts_with("error:")).unwrap_or(0);
    let kept: Vec<&str> = lines[first_error..]
        .iter()
        .filter(|line| !is_expression_echo(line))
        .map(|line| {
            let line = line.strip_prefix("error:").map_or(*line, str::trim_start);
            strip_expression_place(line)
        })
        .collect();
    if kept.is_empty() { message.trim().to_owned() } else { kept.join("\n") }
}

/// lldb's echo of the expression under an error: `    1 | i` and the
/// caret line `      | ^~~`.
fn is_expression_echo(line: &str) -> bool {
    let Some((number, _)) = line.split_once('|') else { return false };
    let number = number.trim();
    number.is_empty() || number.chars().all(|c| c.is_ascii_digit())
}

/// `<user expression 0>:1:1: use of …` → `use of …`.
fn strip_expression_place(line: &str) -> &str {
    let Some(rest) = line.strip_prefix("<user expression ") else { return line };
    let Some((_, rest)) = rest.split_once('>') else { return line };
    // `:1:1: ` (line and column).
    let mut rest = rest;
    while let Some(after) = rest.strip_prefix(':') {
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            rest = after;
            break;
        }
        rest = &after[digits..];
    }
    rest.trim_start()
}

/// The array under `key` of a response body, each element defaulted.
fn parse_list<T: for<'de> serde::Deserialize<'de> + Default>(body: &Value, key: &str) -> Vec<T> {
    body.get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().map(parse_body).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Event, Request};

    #[test]
    fn client_events_decode() {
        let stopped = SessionEvent::from_client(ClientEvent::Event(Event {
            seq: 1,
            event: "stopped".into(),
            body: json!({"reason": "breakpoint", "threadId": 3}),
        }));
        let SessionEvent::Stopped(stopped) = stopped else { panic!() };
        assert_eq!((stopped.reason.as_str(), stopped.thread_id), ("breakpoint", Some(3)));
        let child = SessionEvent::from_client(ClientEvent::Request(Request {
            seq: 2,
            command: "startDebugging".into(),
            arguments: json!({"request": "attach", "configuration": {"__pendingTargetId": "x"}}),
        }));
        let SessionEvent::StartDebugging { arguments: child, request } = child else { panic!() };
        assert_eq!(request.seq, 2);
        assert_eq!(child.request, "attach");
        assert_eq!(child.configuration["__pendingTargetId"], "x");
        let capabilities = SessionEvent::from_client(ClientEvent::Event(Event {
            seq: 3,
            event: "capabilities".into(),
            body: json!({"capabilities": {"supportsRestartRequest": true}}),
        }));
        let SessionEvent::Capabilities(capabilities) = capabilities else { panic!() };
        assert!(capabilities.supports_restart_request);
        assert_eq!(
            SessionEvent::from_client(ClientEvent::Closed(None)),
            SessionEvent::Closed(None)
        );
    }

    #[test]
    fn list_bodies_parse_each_item() {
        let threads: Vec<Thread> = parse_list(
            &json!({"threads": [{"id": 1, "name": "main"}, {"id": 18}]}),
            "threads",
        );
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[1].name, "");
        let none: Vec<Thread> = parse_list(&json!({}), "threads");
        assert!(none.is_empty());
    }

    #[test]
    fn lldb_notes_leave_expression_errors() {
        // What lldb-dap 22 answers for a watch in a frame without symbols,
        // in a C++ frame, in a C frame, and for a hover.
        let fallback = "Falling back to default language. Ran expression as 'Objective C++'.\nerror: <user expression 0>:1:1: use of undeclared identifier 'i'\n    1 | i\n      | ^\n";
        assert_eq!(expression_error(fallback), "use of undeclared identifier 'i'");
        let cpp = "Ran expression as 'C++14'.\nerror: <user expression 3>:1:1: use of undeclared identifier 'nosuch'\n    1 | nosuch\n      | ^~~~~~\n";
        assert_eq!(expression_error(cpp), "use of undeclared identifier 'nosuch'");
        let c = "Expression evaluation in pure C not supported. Ran expression as 'ISO C++'.\nerror: <user expression 4>:1:1: use of undeclared identifier 'queue'\n    1 | queue\n      | ^~~~~\n";
        assert_eq!(expression_error(c), "use of undeclared identifier 'queue'");
        let hover = "<user expression 0>:1:1: use of undeclared identifier 'i'\n   1 | i\n     | ^";
        assert_eq!(expression_error(hover), "use of undeclared identifier 'i'");
        // Two errors stay two lines; other adapters' messages are kept.
        let two = "error: <user expression 1>:1:3: no member named 'x' in 'Cmd'\n    1 | a.x + b\n      | ~ ^\nerror: <user expression 1>:1:7: use of undeclared identifier 'b'\n";
        assert_eq!(expression_error(two), "no member named 'x' in 'Cmd'\nuse of undeclared identifier 'b'");
        assert_eq!(
            expression_error("can't evaluate expressions when the process is running."),
            "can't evaluate expressions when the process is running."
        );
        assert_eq!(expression_error("NameError: name 'x' is not defined"), "NameError: name 'x' is not defined");
    }
}
