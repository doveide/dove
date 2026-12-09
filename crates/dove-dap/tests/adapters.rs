//! End-to-end debugging through real adapters: launch a program, stop at a
//! breakpoint, read its threads, stack and variables, evaluate, continue,
//! and see it exit. They need the adapters and toolchains, so they are
//! ignored by default:
//!
//! ```text
//! cargo test -p dove-dap --test adapters -- --ignored --nocapture
//! ```
//!
//! - `lldb_dap_kestrel`: lldb-dap (LLVM) on the kestrel demo (C++), copied
//!   and built as a fresh CMake Debug build (Ninja) in a temp dir.
//!   `DOVE_KESTREL_DIR` overrides where the demo is (default
//!   `~/code/kestrel-demo`).
//! - `delve_go`: Delve on a Go program written to a temp dir; Delve is
//!   installed with `go install` (dove's on-demand install) when missing.
//! - `debugpy_python`: debugpy on a Python script, installed into dove's
//!   adapters folder when missing.
//! - `js_debug_node`: vscode-js-debug on a Node script (a child session
//!   through `startDebugging`), downloaded when missing.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use dove_dap::{
    AdapterCommand, AdapterId, LaunchConfig, RequestKind, adapter, install,
    protocol::{SourceBreakpoint, StoppedEvent, Variable},
    session::{Granularity, Session, SessionEvent, StartOptions, Started},
};
use smol::channel::Receiver;

const STEP: Duration = Duration::from_secs(60);

fn adapter_or_install(id: AdapterId) -> AdapterCommand {
    if let Some(command) = adapter::find(id) {
        eprintln!("{}: found {}", id.label(), command.program.display());
        return command;
    }
    assert!(install::installable(id), "{} is missing and dove cannot install it", id.label());
    eprintln!("{}: not found, installing: {}", id.label(), install::describe(id));
    let cancel = AtomicBool::new(false);
    let mut report = |progress: install::Progress| eprintln!("  {}", progress.message);
    let command = install::install(id, &mut report, &cancel).expect("install the adapter");
    eprintln!("{}: installed {}", id.label(), command.program.display());
    command
}

fn config(adapter: AdapterId, name: &str, program: &Path, cwd: &Path) -> LaunchConfig {
    LaunchConfig {
        name: name.to_owned(),
        adapter,
        request: RequestKind::Launch,
        program: Some(program.to_path_buf()),
        args: Vec::new(),
        cwd: Some(cwd.to_path_buf()),
        env: Default::default(),
        stop_on_entry: false,
        pid: None,
        mode: None,
        description: String::new(),
        extra: Default::default(),
        build_first: false,
        lldb_vscode: false,
    }
}

/// Read events until `pick` returns something, collecting output.
async fn wait_for<T>(
    events: &Receiver<dove_dap::ClientEvent>,
    output: &mut String,
    mut pick: impl FnMut(&SessionEvent) -> Option<T>,
) -> T {
    let deadline = Instant::now() + STEP;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = smol::future::or(async { events.recv().await.ok() }, async {
            smol::Timer::after(left).await;
            None
        })
        .await
        .expect("timed out waiting for the adapter");
        let event = SessionEvent::from_client(event);
        match &event {
            SessionEvent::Output(out) => output.push_str(&out.output),
            // Delve and CodeLLDB run the program with their own stdio: its
            // output is the adapter process's output.
            SessionEvent::Log(line) => {
                eprintln!("  adapter: {line}");
                output.push_str(line);
                output.push('\n');
            }
            SessionEvent::Closed(Some(reason)) => panic!("the adapter closed the connection: {reason}"),
            _ => {}
        }
        if let Some(found) = pick(&event) {
            return found;
        }
    }
}

async fn stopped(events: &Receiver<dove_dap::ClientEvent>, output: &mut String) -> StoppedEvent {
    wait_for(events, output, |event| match event {
        SessionEvent::Stopped(stopped) => Some(stopped.clone()),
        _ => None,
    })
    .await
}

/// The top frame's (or, with `frame`, that frame's) non-expensive variables.
async fn locals(session: &Session, thread: i64) -> (Vec<Variable>, dove_dap::protocol::StackFrame) {
    let (frames, _) = session.stack_trace(thread, 20).await.expect("stack trace");
    eprintln!(
        "  stack: {}",
        frames.iter().map(|frame| format!("{}:{}", frame.name, frame.line)).collect::<Vec<_>>().join(" <- ")
    );
    let frame = frames.into_iter().next().expect("a frame");
    let scopes = session.scopes(frame.id).await.expect("scopes");
    let mut variables = Vec::new();
    for scope in scopes.iter().filter(|scope| !scope.expensive) {
        variables.extend(session.variables(scope.variables_reference).await.expect("variables"));
    }
    eprintln!(
        "  variables: {}",
        variables.iter().map(|v| format!("{} = {}", v.name, v.value)).collect::<Vec<_>>().join(", ")
    );
    (variables, frame)
}

fn value<'a>(variables: &'a [Variable], name: &str) -> &'a str {
    &variables
        .iter()
        .find(|variable| variable.name == name)
        .unwrap_or_else(|| panic!("no variable {name}"))
        .value
}

async fn finish(session: &Session, events: &Receiver<dove_dap::ClientEvent>, output: &mut String) -> i64 {
    let code = wait_for(events, output, |event| match event {
        SessionEvent::Exited(exited) => Some(exited.exit_code),
        _ => None,
    })
    .await;
    session.stop().await;
    code
}

fn kestrel_dir() -> PathBuf {
    std::env::var_os("DOVE_KESTREL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| dove_os::paths::home_dir().unwrap().join("code").join("kestrel-demo"))
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Configure and build the demo's sources in a fresh CMake Debug build
/// (Ninja) under `dir`, leaving the user's own build folder alone.
fn build_kestrel(dir: &Path, extra_flags: Option<&str>) -> bool {
    let build = dir.join("build");
    let mut configure = Command::new("cmake");
    configure.arg("-S").arg(dir).arg("-B").arg(&build).args(["-G", "Ninja", "-DCMAKE_BUILD_TYPE=Debug"]);
    if let Some(flags) = extra_flags {
        configure.arg(format!("-DCMAKE_CXX_FLAGS={flags}"));
    }
    configure.status().expect("run cmake").success()
        && Command::new("cmake")
            .arg("--build")
            .arg(&build)
            .args(["--target", "kestrel"])
            .status()
            .expect("run cmake --build")
            .success()
}

#[test]
#[ignore = "needs lldb-dap, cmake, ninja and the kestrel demo"]
fn lldb_dap_kestrel() {
    let source = kestrel_dir();
    let work = tempfile::tempdir().unwrap();
    let root = work.path().to_path_buf();
    std::fs::copy(source.join("CMakeLists.txt"), root.join("CMakeLists.txt")).unwrap();
    copy_tree(&source.join("src"), &root.join("src"));
    copy_tree(&source.join("tests"), &root.join("tests"));
    if !build_kestrel(&root, None) {
        // The demo carries a deliberate compile error for the problems
        // pane (`flush()` undeclared in render/queue.cpp); define it away
        // for this build only, without touching the sources.
        eprintln!("  the demo does not compile as is; building with -Dflush()=((void)0)");
        let _ = std::fs::remove_dir_all(root.join("build"));
        assert!(build_kestrel(&root, Some("-Dflush()=((void)0)")), "cmake --build failed");
    }
    let build = root.join("build");
    let program = build.join(format!("kestrel{}", std::env::consts::EXE_SUFFIX));
    let main = root.join("src").join("main.cpp");
    let command = adapter_or_install(AdapterId::LldbDap);
    let options = StartOptions {
        // `queue.submit({i, 0.5f});` in the loop, every 100th pass.
        breakpoints: vec![(
            main.clone(),
            vec![SourceBreakpoint {
                line: 8,
                hit_condition: Some("100".into()),
                ..Default::default()
            }],
        )],
        ..Default::default()
    };
    smol::block_on(async {
        let Started { session, breakpoints } = Session::start(&command, config(AdapterId::LldbDap, "kestrel", &program, &root), &options)
            .await
            .expect("start lldb-dap");
        eprintln!("  breakpoints: {breakpoints:?}");
        let events = session.events();
        let mut output = String::new();
        let stop = stopped(&events, &mut output).await;
        eprintln!("  stopped: {stop:?}");
        assert_eq!(stop.reason, "breakpoint");
        let thread = stop.thread_id.expect("a thread");
        let threads = session.threads().await.expect("threads");
        assert!(threads.iter().any(|t| t.id == thread));
        let (variables, frame) = locals(&session, thread).await;
        assert_eq!(frame.line, 8);
        assert!(frame.source.and_then(|s| s.path).is_some_and(|p| p.to_lowercase().ends_with("main.cpp")));
        // The 100th hit: i is 99.
        assert_eq!(value(&variables, "i"), "99");
        let queue = variables.iter().find(|v| v.name == "queue").expect("queue");
        assert!(queue.variables_reference > 0, "queue has members");
        let members = session.variables(queue.variables_reference).await.expect("members");
        eprintln!("  queue: {}", members.iter().map(|m| format!("{} = {}", m.name, m.value)).collect::<Vec<_>>().join(", "));
        assert!(!members.is_empty());
        // (`repl` makes lldb-dap print `(int) $0 = 100`; `watch` gives the value.)
        let sum = session.evaluate("i + 1", Some(frame.id), "watch").await.expect("evaluate");
        assert_eq!(sum.result, "100");
        // Step over, then continue: lldb's hit count is an ignore count, so
        // every hit after the 100th breaks (i = 100).
        session.step_over(thread, Granularity::Line).await.expect("next");
        let stop = stopped(&events, &mut output).await;
        assert_eq!(stop.reason, "step");
        session.resume(thread).await.expect("continue");
        let stop = stopped(&events, &mut output).await;
        let (variables, _) = locals(&session, stop.thread_id.unwrap_or(thread)).await;
        assert_eq!(value(&variables, "i"), "100");
        // Without breakpoints it runs to the end.
        session.set_breakpoints(&main, &[]).await.expect("clear breakpoints");
        session.resume(thread).await.expect("continue");
        let code = finish(&session, &events, &mut output).await;
        eprintln!("  output: {output:?}");
        assert_eq!(code, 0);
    });
}

const GO_PROGRAM: &str = r#"package main

import "fmt"

func add(a, b int) int {
	sum := a + b
	return sum
}

func main() {
	total := 0
	for i := 0; i < 3; i++ {
		total = add(total, i)
	}
	fmt.Println("total", total)
}
"#;

#[test]
#[ignore = "needs go (Delve is installed on demand)"]
fn delve_go() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("go.mod"), "module demo\n\ngo 1.21\n").unwrap();
    let main = root.join("main.go");
    std::fs::write(&main, GO_PROGRAM).unwrap();
    let command = adapter_or_install(AdapterId::Delve);
    let mut launch = config(AdapterId::Delve, "demo", root, root);
    launch.mode = Some("debug".into());
    let options = StartOptions {
        // `return sum`, only when b is 2 (the third call).
        breakpoints: vec![(
            main.clone(),
            vec![SourceBreakpoint {
                line: 7,
                condition: Some("b == 2".into()),
                ..Default::default()
            }],
        )],
        ..Default::default()
    };
    smol::block_on(async {
        let Started { session, breakpoints } = Session::start(&command, launch, &options).await.expect("start dlv");
        eprintln!("  breakpoints: {breakpoints:?}");
        assert!(breakpoints[0].1[0].verified);
        let events = session.events();
        let mut output = String::new();
        let stop = stopped(&events, &mut output).await;
        eprintln!("  stopped: {stop:?}");
        assert_eq!(stop.reason, "breakpoint");
        let thread = stop.thread_id.expect("a goroutine");
        let threads = session.threads().await.expect("goroutines");
        eprintln!("  goroutines: {}", threads.len());
        let (variables, frame) = locals(&session, thread).await;
        assert_eq!(frame.line, 7);
        assert_eq!(value(&variables, "a"), "1");
        assert_eq!(value(&variables, "b"), "2");
        assert_eq!(value(&variables, "sum"), "3");
        let product = session.evaluate("a * 10 + b", Some(frame.id), "repl").await.expect("evaluate");
        assert_eq!(product.result, "12");
        // Out to main: total is still 1 before the assignment completes.
        session.step_out(thread).await.expect("step out");
        let stop = stopped(&events, &mut output).await;
        let (variables, _) = locals(&session, stop.thread_id.unwrap_or(thread)).await;
        assert!(variables.iter().any(|v| v.name == "total"));
        session.resume(thread).await.expect("continue");
        let code = finish(&session, &events, &mut output).await;
        eprintln!("  output: {output:?}");
        assert_eq!(code, 0);
        assert!(output.contains("total 3"), "program output: {output:?}");
    });
}

#[test]
#[ignore = "needs Python (debugpy is installed on demand)"]
fn debugpy_python() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("app.py");
    std::fs::write(
        &script,
        "def area(w, h):\n    result = w * h\n    return result\n\nprint('area', area(6, 7))\n",
    )
    .unwrap();
    let command = adapter_or_install(AdapterId::Debugpy);
    let options = StartOptions {
        breakpoints: vec![(script.clone(), vec![SourceBreakpoint { line: 3, ..Default::default() }])],
        ..Default::default()
    };
    smol::block_on(async {
        let Started { session, .. } =
            Session::start(&command, config(AdapterId::Debugpy, "app", &script, dir.path()), &options)
                .await
                .expect("start debugpy");
        let events = session.events();
        let mut output = String::new();
        let stop = stopped(&events, &mut output).await;
        let thread = stop.thread_id.expect("a thread");
        let (variables, frame) = locals(&session, thread).await;
        assert_eq!(frame.line, 3);
        assert_eq!(value(&variables, "result"), "42");
        session.resume(thread).await.expect("continue");
        let code = finish(&session, &events, &mut output).await;
        assert_eq!(code, 0);
        assert!(output.contains("area 42"), "program output: {output:?}");
    });
}

#[test]
#[ignore = "needs node (js-debug is downloaded on demand)"]
fn js_debug_node() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("app.js");
    std::fs::write(
        &script,
        "function area(w, h) {\n  const result = w * h;\n  return result;\n}\nconsole.log('area', area(6, 7));\n",
    )
    .unwrap();
    let command = adapter_or_install(AdapterId::JsDebug);
    let options = StartOptions {
        breakpoints: vec![(script.clone(), vec![SourceBreakpoint { line: 3, ..Default::default() }])],
        ..Default::default()
    };
    smol::block_on(async {
        let Started { session: parent, .. } =
            Session::start(&command, config(AdapterId::JsDebug, "app", &script, dir.path()), &options)
                .await
                .expect("start js-debug");
        let parent_events = parent.events();
        let mut output = String::new();
        // js-debug runs the program in a child session it asks for.
        let (request, arguments) = wait_for(&parent_events, &mut output, |event| match event {
            SessionEvent::StartDebugging { request, arguments } => Some((request.clone(), arguments.clone())),
            _ => None,
        })
        .await;
        parent.respond(&request, true).expect("answer startDebugging");
        let Started { session, .. } = parent.start_child(arguments, &options).await.expect("child session");
        let events = session.events();
        let stop = stopped(&events, &mut output).await;
        let thread = stop.thread_id.expect("a thread");
        let (variables, frame) = locals(&session, thread).await;
        assert_eq!(frame.line, 3);
        assert_eq!(value(&variables, "result"), "42");
        session.resume(thread).await.expect("continue");
        wait_for(&events, &mut output, |event| matches!(event, SessionEvent::Terminated(_)).then_some(())).await;
        session.stop().await;
        parent.stop().await;
        assert!(output.contains("area 42"), "program output: {output:?}");
    });
}
