//! Debug test: run one test under dove's DAP debugger. The runner says what
//! to launch ([`DebugTarget`]): a native test binary under lldb-dap, a Go
//! package in Delve's test mode, pytest under debugpy, a Node script under
//! js-debug, or `dotnet test` whose test host netcoredbg attaches to. A
//! runner with no target falls back, labelled as such, to its command-line
//! debugger in a terminal.

use std::{
    io::{BufRead, BufReader},
    process::Stdio,
};

use dove_dap::{
    adapter::AdapterId,
    launch::{LaunchConfig, RequestKind},
};
use dove_tests::{DebugTarget, Project, TestCase};
use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::{
    panes::debug as debugger,
    project::NoticeLevel,
    workspace::{Workspace, notify},
};

/// What starting a debug session for a target takes.
enum Launch {
    Ready(LaunchConfig),
    /// Start this `dotnet test`, then attach to the test host it reports.
    Host(dove_tests::Command),
}

/// Debug `case` of `project`: find what to launch (in the background: a
/// cargo test binary may need building), then hand it to the debugger.
pub fn start(project: Project, case: TestCase, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let name = case.name.clone();
    let target = cx.background_executor().spawn({
        let (project, case) = (project.clone(), case.clone());
        async move { dove_tests::runner(project.kind).debug_target(&project, &case) }
    });
    cx.spawn(async move |cx| {
        let launch = match target.await {
            Ok(target) => plan(&name, target),
            Err(reason) => {
                let command = dove_tests::runner(project.kind).debug(&project, &case);
                let _ = handle.update(cx, |_, window, cx| {
                    if command.is_ok() {
                        notify(
                            window,
                            cx,
                            NoticeLevel::Info,
                            format!("{reason}. Debugging {name} with the command-line debugger in a terminal instead."),
                        );
                    }
                    let _ = workspace.update(cx, |workspace, cx| workspace.debug_test(command, window, cx));
                });
                return;
            }
        };
        let config = match launch {
            Launch::Ready(config) => config,
            Launch::Host(command) => {
                let host = cx.background_executor().spawn(async move { start_host(&command) }).await;
                match host {
                    Ok(pid) => attach_config(&name, pid),
                    Err(message) => {
                        let _ = handle.update(cx, |_, window, cx| notify(window, cx, NoticeLevel::Error, message));
                        return;
                    }
                }
            }
        };
        let _ = handle.update(cx, |_, window, cx| {
            let handle = window.window_handle();
            debugger::store(cx).update(cx, |store, cx| store.launch_config(config, Some(handle), cx));
        });
    })
    .detach();
}

/// The launch configuration (or the host to start first) for a target.
fn plan(name: &str, target: DebugTarget) -> Launch {
    let mut extra = Map::new();
    let (adapter, program, args, cwd, env, mode, description) = match target {
        DebugTarget::Native { program, args, cwd, env } => {
            let description = describe(&program.to_string_lossy(), &args);
            let is_rust = env.iter().any(|(key, _)| key.starts_with("CARGO_")) || cwd.join("Cargo.toml").is_file();
            let adapter = if is_rust { AdapterId::CodeLldb } else { AdapterId::LldbDap };
            (adapter, Some(program), args, Some(cwd), env, None, description)
        }
        DebugTarget::GoTest { package_dir, args } => {
            let description = describe(&format!("go test {}", package_dir.display()), &args);
            (AdapterId::Delve, Some(package_dir.clone()), args, Some(package_dir), Vec::new(), Some("test".to_owned()), description)
        }
        DebugTarget::PythonModule { python, module, args, cwd } => {
            let description = describe(&format!("python -m {module}"), &args);
            extra.insert("module".into(), Value::String(module));
            extra.insert("python".into(), json!(python.to_string_lossy()));
            (AdapterId::Debugpy, None, args, Some(cwd), Vec::new(), None, description)
        }
        DebugTarget::Node { program, runtime_args, args, cwd } => {
            let description = describe(&format!("node {}", program.display()), &args);
            if !runtime_args.is_empty() {
                extra.insert("runtimeArgs".into(), json!(runtime_args));
            }
            (AdapterId::JsDebug, Some(program), args, Some(cwd), Vec::new(), None, description)
        }
        DebugTarget::DotnetHost { command } => return Launch::Host(command),
    };
    Launch::Ready(LaunchConfig {
        name: name.to_owned(),
        adapter,
        request: RequestKind::Launch,
        program,
        args,
        cwd,
        env: env.into_iter().collect(),
        stop_on_entry: false,
        pid: None,
        mode,
        description,
        extra,
        build_first: false,
        lldb_vscode: false,
    })
}

/// netcoredbg attaching to a .NET test host.
fn attach_config(name: &str, pid: u32) -> LaunchConfig {
    LaunchConfig {
        name: name.to_owned(),
        adapter: AdapterId::Netcoredbg,
        request: RequestKind::Attach,
        program: None,
        args: Vec::new(),
        cwd: None,
        env: Default::default(),
        stop_on_entry: false,
        pid: Some(pid),
        mode: None,
        description: format!("dotnet test host {pid}"),
        extra: Map::new(),
        build_first: false,
        lldb_vscode: false,
    }
}

/// "go test ./orders -test.run ^TestGetOrder$", for the run pill.
fn describe(program: &str, args: &[String]) -> String {
    let mut text = program.to_owned();
    for arg in args {
        text.push(' ');
        text.push_str(arg);
    }
    text
}

/// The test host's process id in VSTest's `Process Id: 12345, Name:
/// testhost` line.
fn host_pid(line: &str) -> Option<u32> {
    let rest = line.split("Process Id:").nth(1)?;
    let digits: String = rest.trim_start().chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Start `dotnet test` with host debugging on and wait for its test host's
/// process id (blocking). The rest of its output is drained so it never
/// blocks on a full pipe; it ends when the debugged test run does.
fn start_host(command: &dove_tests::Command) -> Result<u32, String> {
    let mut process = std::process::Command::new(&command.program);
    process
        .args(&command.args)
        .current_dir(&command.cwd)
        .envs(command.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    dove_os::spawn::quiet(&mut process);
    let mut child = process.spawn().map_err(|err| format!("could not start {}: {err}", command.display()))?;
    let stdout = child.stdout.take().ok_or("dotnet test has no output")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut tail = Vec::new();
    for line in lines.by_ref() {
        let Ok(line) = line else { break };
        if let Some(pid) = host_pid(&line) {
            std::thread::spawn(move || {
                for _ in lines {}
                let _ = child.wait();
            });
            return Ok(pid);
        }
        tail.push(line);
        if tail.len() > 20 {
            tail.remove(0);
        }
    }
    let _ = child.wait();
    Err(format!("dotnet test ended before its test host waited for a debugger:\n{}", tail.join("\n")))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    // `gpui_kit::*` brings gpui's `test`; these are plain tests.
    use core::prelude::v1::test;

    fn ready(launch: Launch) -> LaunchConfig {
        match launch {
            Launch::Ready(config) => config,
            Launch::Host(_) => panic!("expected a launch configuration"),
        }
    }

    #[test]
    fn targets_pick_their_adapters() {
        let rust = ready(plan(
            "grid::resize",
            DebugTarget::Native {
                program: PathBuf::from("/t/deps/dove_terminal-1.exe"),
                args: vec!["grid::resize".into(), "--exact".into()],
                cwd: PathBuf::from("/p/crates/dove-terminal"),
                env: vec![("CARGO_PKG_NAME".into(), "dove-terminal".into())],
            },
        ));
        assert_eq!(rust.adapter, AdapterId::CodeLldb);
        assert_eq!(rust.env.get("CARGO_PKG_NAME").map(String::as_str), Some("dove-terminal"));
        assert!(!rust.build_first);

        let cpp = ready(plan(
            "math.add",
            DebugTarget::Native {
                program: PathBuf::from("/p/build/tests"),
                args: vec!["--gtest_filter=math.add".into()],
                cwd: PathBuf::from("/p"),
                env: Vec::new(),
            },
        ));
        assert_eq!(cpp.adapter, AdapterId::LldbDap);

        let go = ready(plan(
            "TestGetOrder",
            DebugTarget::GoTest { package_dir: PathBuf::from("/p/orders"), args: vec!["-test.run".into(), "^TestGetOrder$".into()] },
        ));
        assert_eq!((go.adapter, go.mode.as_deref()), (AdapterId::Delve, Some("test")));

        let python = ready(plan(
            "test_get",
            DebugTarget::PythonModule {
                python: PathBuf::from("/p/.venv/bin/python"),
                module: "pytest".into(),
                args: vec!["tests/test_api.py::test_get".into()],
                cwd: PathBuf::from("/p"),
            },
        ));
        assert_eq!(python.adapter, AdapterId::Debugpy);
        assert_eq!(python.extra.get("module"), Some(&json!("pytest")));
        assert!(python.program.is_none());

        let node = ready(plan(
            "math › adds",
            DebugTarget::Node {
                program: PathBuf::from("/p/test/math.test.js"),
                runtime_args: vec!["--test-name-pattern=^adds$".into()],
                args: Vec::new(),
                cwd: PathBuf::from("/p"),
            },
        ));
        assert_eq!(node.adapter, AdapterId::JsDebug);
        assert_eq!(node.extra.get("runtimeArgs"), Some(&json!(["--test-name-pattern=^adds$"])));

        let host = plan("Tests.Orders.Get", DebugTarget::DotnetHost { command: dove_tests::Command::new("dotnet", "/p").arg("test") });
        assert!(matches!(host, Launch::Host(_)));
        let attach = attach_config("Tests.Orders.Get", 4242);
        assert_eq!((attach.adapter, attach.request, attach.pid), (AdapterId::Netcoredbg, RequestKind::Attach, Some(4242)));
    }

    #[test]
    fn reads_the_test_host_pid() {
        assert_eq!(host_pid("Process Id: 12345, Name: testhost"), Some(12345));
        assert_eq!(host_pid("  Process Id: 77"), Some(77));
        assert_eq!(host_pid("Host debugging is enabled."), None);
    }
}
