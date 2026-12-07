//! DAP messages and the bodies dove reads and sends. Every field an adapter
//! may leave out is defaulted, and unknown fields are ignored, so adapters
//! that speak older or newer revisions of the protocol still parse.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One message on the wire.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Message {
    Request(Request),
    Response(Response),
    Event(Event),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub seq: i64,
    pub command: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    #[serde(default)]
    pub seq: i64,
    pub request_seq: i64,
    pub success: bool,
    pub command: String,
    /// On failure, a short reason (`cancelled`, `notStopped`) or the error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
}

impl Response {
    /// The human error of a failed response: the body's formatted error
    /// when there is one, else the message.
    pub fn error_text(&self) -> String {
        let format = self
            .body
            .get("error")
            .and_then(|error| error.get("format"))
            .and_then(Value::as_str)
            .map(|format| fill_error_format(format, self.body.get("error").and_then(|e| e.get("variables"))));
        format
            .or_else(|| self.message.clone())
            .unwrap_or_else(|| format!("{} failed", self.command))
    }
}

/// `{name}` placeholders of an error format filled from its variables.
fn fill_error_format(format: &str, variables: Option<&Value>) -> String {
    let Some(variables) = variables.and_then(Value::as_object) else {
        return format.to_owned();
    };
    let mut text = format.to_owned();
    for (name, value) in variables {
        let value = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
        text = text.replace(&format!("{{{name}}}"), &value);
    }
    text
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(default)]
    pub seq: i64,
    pub event: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
}

/// What an adapter can do (the `initialize` response).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Capabilities {
    pub supports_configuration_done_request: bool,
    pub supports_function_breakpoints: bool,
    pub supports_conditional_breakpoints: bool,
    pub supports_hit_conditional_breakpoints: bool,
    pub supports_evaluate_for_hovers: bool,
    pub exception_breakpoint_filters: Vec<ExceptionBreakpointsFilter>,
    pub supports_step_back: bool,
    pub supports_set_variable: bool,
    pub supports_restart_frame: bool,
    pub supports_goto_targets_request: bool,
    pub supports_step_in_targets_request: bool,
    pub supports_completions_request: bool,
    pub supports_modules_request: bool,
    pub supports_restart_request: bool,
    pub supports_exception_options: bool,
    pub supports_value_formatting_options: bool,
    pub supports_exception_info_request: bool,
    pub support_terminate_debuggee: bool,
    pub support_suspend_debuggee: bool,
    pub supports_delayed_stack_trace_loading: bool,
    pub supports_loaded_sources_request: bool,
    pub supports_log_points: bool,
    pub supports_terminate_threads_request: bool,
    pub supports_set_expression: bool,
    pub supports_terminate_request: bool,
    pub supports_data_breakpoints: bool,
    pub supports_read_memory_request: bool,
    pub supports_disassemble_request: bool,
    pub supports_cancel_request: bool,
    pub supports_breakpoint_locations_request: bool,
    pub supports_clipboard_context: bool,
    pub supports_stepping_granularity: bool,
    pub supports_instruction_breakpoints: bool,
    pub supports_exception_filter_options: bool,
    pub supports_single_thread_execution_requests: bool,
}

/// A kind of exception the adapter can break on ("Uncaught exceptions",
/// "Panics", "C++ throw").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExceptionBreakpointsFilter {
    pub filter: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// On unless the user turns it off.
    pub default: bool,
    pub supports_condition: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Non-zero when the source has no file and is read with `source`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_reference: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation_hint: Option<String>,
}

impl Source {
    /// The file on disk this source is, when it is one (`is_file` says
    /// whether a path is a file there). lldb-dap names code that has no
    /// source by its module, a backtick and the symbol
    /// (``C:\Windows\System32\ntdll.dll`NtWaitForWorkViaWorkerFactory``) and
    /// serves its disassembly through `sourceReference`; a runtime built
    /// elsewhere names a path that is not on this computer
    /// (`/home/runner/…/crtexe.c`). Neither is a file to open.
    pub fn file(&self, is_file: impl Fn(&std::path::Path) -> bool) -> Option<&std::path::Path> {
        let path = std::path::Path::new(self.path.as_deref().filter(|path| !path.is_empty())?);
        (self.module().is_none() && is_file(path)).then_some(path)
    }

    /// Whether the adapter serves this source's text (`source`).
    pub fn has_reference(&self) -> bool {
        self.source_reference.is_some_and(|reference| reference > 0)
    }

    /// The module of lldb's `module`symbol` name for code without a source
    /// (`ntdll.dll`).
    pub fn module(&self) -> Option<&str> {
        let path = self.path.as_deref()?;
        let name = path.rsplit(['/', '\\']).next()?;
        let (module, symbol) = name.split_once('`')?;
        (!module.is_empty() && !symbol.is_empty()).then_some(module)
    }
}

/// A breakpoint as dove asks for it (`setBreakpoints`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SourceBreakpoint {
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}

/// A breakpoint as the adapter set it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Breakpoint {
    pub id: Option<i64>,
    pub verified: bool,
    pub message: Option<String>,
    pub source: Option<Source>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub end_line: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FunctionBreakpoint {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
}

/// What `dataBreakpointInfo` says about watching a value: the id to set a
/// data breakpoint with, or `None` (and why, in `description`) when the
/// value can't be watched.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DataBreakpointInfo {
    pub data_id: Option<String>,
    pub description: String,
    /// `read`, `write`, `readWrite`.
    pub access_types: Option<Vec<String>>,
    pub can_persist: Option<bool>,
}

/// A data breakpoint (a watchpoint): stop when the value of `data_id`
/// is accessed as `access_type`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DataBreakpoint {
    pub data_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Thread {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StackFrame {
    pub id: i64,
    pub name: String,
    pub source: Option<Source>,
    /// 1-based (dove asks for 1-based lines); 0 when there is no source.
    pub line: u32,
    pub column: u32,
    pub end_line: Option<u32>,
    pub module_id: Option<Value>,
    /// `normal`, `label` or `subtle` (frames of libraries).
    pub presentation_hint: Option<String>,
    pub instruction_pointer_reference: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Scope {
    pub name: String,
    /// `arguments`, `locals` or `registers`.
    pub presentation_hint: Option<String>,
    pub variables_reference: i64,
    pub named_variables: Option<u32>,
    pub indexed_variables: Option<u32>,
    /// Costly to read: shown collapsed and read only when opened.
    pub expensive: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(rename = "type")]
    pub type_: Option<String>,
    /// Non-zero when the value has children, read with `variables`.
    pub variables_reference: i64,
    pub named_variables: Option<u32>,
    pub indexed_variables: Option<u32>,
    pub evaluate_name: Option<String>,
    pub presentation_hint: Option<VariablePresentationHint>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VariablePresentationHint {
    pub kind: Option<String>,
    pub attributes: Vec<String>,
    pub visibility: Option<String>,
    pub lazy: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EvaluateResponse {
    pub result: String,
    #[serde(rename = "type")]
    pub type_: Option<String>,
    pub variables_reference: i64,
    pub named_variables: Option<u32>,
    pub indexed_variables: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetVariableResponse {
    pub value: String,
    #[serde(rename = "type")]
    pub type_: Option<String>,
    pub variables_reference: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExceptionInfoResponse {
    pub exception_id: String,
    pub description: Option<String>,
    pub break_mode: String,
}

/// The `stopped` event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StoppedEvent {
    /// `step`, `breakpoint`, `exception`, `pause`, `entry`, `goto`,
    /// `function breakpoint`, `data breakpoint`, `instruction breakpoint`.
    pub reason: String,
    pub description: Option<String>,
    pub thread_id: Option<i64>,
    pub preserve_focus_hint: bool,
    pub text: Option<String>,
    pub all_threads_stopped: bool,
    pub hit_breakpoint_ids: Vec<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContinuedEvent {
    pub thread_id: i64,
    pub all_threads_continued: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadEvent {
    /// `started` or `exited`.
    pub reason: String,
    pub thread_id: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutputEvent {
    /// `console`, `important`, `stdout`, `stderr`, `telemetry`.
    pub category: Option<String>,
    pub output: String,
    pub group: Option<String>,
    pub variables_reference: Option<i64>,
    pub source: Option<Source>,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BreakpointEvent {
    /// `changed`, `new` or `removed`.
    pub reason: String,
    pub breakpoint: Breakpoint,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExitedEvent {
    pub exit_code: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminatedEvent {
    /// Adapter-defined data a `restart` should pass back.
    pub restart: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessEvent {
    pub name: String,
    pub system_process_id: Option<u32>,
    pub start_method: Option<String>,
}

/// The `startDebugging` reverse request (js-debug starts a child session
/// for each process or page it debugs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StartDebuggingArguments {
    pub configuration: Value,
    /// `launch` or `attach`.
    pub request: String,
}

/// Parse an event's or response's body, defaulting what the adapter left
/// out (a missing body parses as an empty object).
pub fn parse_body<T: for<'de> Deserialize<'de> + Default>(body: &Value) -> T {
    if body.is_null() {
        return T::default();
    }
    serde_json::from_value(body.clone()).unwrap_or_else(|err| {
        log::debug!("dap: unexpected body {body}: {err}");
        T::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_parse_by_type() {
        let event: Message = serde_json::from_value(json!({
            "seq": 7, "type": "event", "event": "stopped",
            "body": {"reason": "breakpoint", "threadId": 18, "allThreadsStopped": true, "hitBreakpointIds": [1]}
        }))
        .unwrap();
        let Message::Event(event) = event else { panic!() };
        let stopped: StoppedEvent = parse_body(&event.body);
        assert_eq!(stopped.reason, "breakpoint");
        assert_eq!(stopped.thread_id, Some(18));
        assert!(stopped.all_threads_stopped);
        assert_eq!(stopped.hit_breakpoint_ids, vec![1]);

        let response: Message = serde_json::from_value(json!({
            "seq": 8, "type": "response", "request_seq": 3, "success": false, "command": "evaluate",
            "message": "error", "body": {"error": {"id": 1, "format": "could not find {name}", "variables": {"name": "x"}}}
        }))
        .unwrap();
        let Message::Response(response) = response else { panic!() };
        assert_eq!(response.error_text(), "could not find x");

        // Requests serialize as the adapter expects, without null arguments.
        let request = Message::Request(Request {
            seq: 1,
            command: "threads".into(),
            arguments: Value::Null,
        });
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"type": "request", "seq": 1, "command": "threads"})
        );
    }

    #[test]
    fn bodies_default_missing_fields() {
        let variable: Variable = parse_body(&json!({"name": "id", "value": "4182", "type": "int"}));
        assert_eq!(variable.type_.as_deref(), Some("int"));
        assert_eq!(variable.variables_reference, 0);
        let capabilities: Capabilities = parse_body(&json!({
            "supportsConfigurationDoneRequest": true,
            "exceptionBreakpointFilters": [{"filter": "cpp_throw", "label": "C++: on throw"}],
            "somethingNew": 1
        }));
        assert!(capabilities.supports_configuration_done_request);
        assert_eq!(capabilities.exception_breakpoint_filters[0].filter, "cpp_throw");
        let frame: StackFrame = parse_body(&Value::Null);
        assert_eq!(frame, StackFrame::default());
    }

    #[test]
    fn only_sources_on_disk_are_files() {
        let source = |value: Value| -> Source { parse_body(&value) };
        let on_disk = |path: &std::path::Path| path.to_string_lossy().ends_with("main.cpp");
        // A file of the program.
        let main = source(json!({"name": "main.cpp", "path": "C:\\code\\kestrel\\src\\main.cpp"}));
        assert_eq!(main.file(on_disk), Some(std::path::Path::new("C:\\code\\kestrel\\src\\main.cpp")));
        assert_eq!(main.module(), None);
        // lldb-dap's disassembly of a system DLL's function.
        let ntdll = source(json!({
            "name": "NtWaitForWorkViaWorkerFactory",
            "path": "C:\\Windows\\System32\\ntdll.dll`NtWaitForWorkViaWorkerFactory",
            "presentationHint": "deemphasize",
            "sourceReference": 1
        }));
        assert_eq!(ntdll.file(|_| true), None);
        assert!(ntdll.has_reference());
        assert_eq!(ntdll.module(), Some("ntdll.dll"));
        // A runtime built on another machine: the path is not here.
        let crt = source(json!({"name": "crtexe.c", "path": "/home/runner/work/mingw-w64-crt/crt/crtexe.c"}));
        assert_eq!(crt.file(on_disk), None);
        assert!(!crt.has_reference());
        // js-debug's sources without a file, and frames without any source.
        let eval = source(json!({"name": "<eval>/VM12", "sourceReference": 12}));
        assert_eq!(eval.file(|_| true), None);
        assert!(eval.has_reference());
        assert_eq!(source(json!({"path": ""})).file(|_| true), None);
        assert!(!source(json!({"sourceReference": 0})).has_reference());
    }
}
