//! `flock guards backtest` under `DOVE_HOME` reads the test home's store and
//! guards, never the user's `%APPDATA%\dove` (Windows' known-folder lookup
//! ignores the variables a harness sets).

use std::process::Command;

/// Where dove's agent directory sits inside a home folder.
fn agent_dir_in(home: &std::path::Path) -> std::path::PathBuf {
    let config = if cfg!(windows) {
        home.join("AppData").join("Roaming")
    } else if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else {
        home.join(".config")
    };
    config.join("dove").join("agent")
}

#[test]
fn backtest_reads_the_store_under_dove_home() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let agent_dir = agent_dir_in(home.path());
    // A guard only the test home has.
    let guards = agent_dir.join("guards");
    std::fs::create_dir_all(&guards).unwrap();
    std::fs::write(guards.join("test-home-only.md"), "---\ncondition: 'Box::leak'\nscope: 'tool:edit(*.rs)'\n---\nNever leak.\n").unwrap();
    // One saved chat whose edit it catches.
    let store = dove_agent::SessionStore::open(&agent_dir).unwrap();
    let session = store.create(&project).unwrap();
    let edit = dove_llm::Content::ToolCall {
        id: "e".into(),
        name: "edit".into(),
        arguments: serde_json::json!({ "path": "src/a.rs", "new_string": "Box::leak(b)" }),
        thought_signature: None,
    };
    let message = dove_llm::AssistantMessage {
        content: vec![edit],
        api: dove_llm::Api::AnthropicMessages,
        provider: "fake".into(),
        model: "m1".into(),
        usage: dove_llm::Usage::default(),
        stop_reason: dove_llm::StopReason::ToolUse,
        error_message: None,
        response_id: None,
        timestamp: 1,
    };
    store.append(&session.id, dove_agent::EntryBody::Message { message: dove_llm::Message::Assistant(message) }).unwrap();
    drop(store);

    // The rest of the environment (APPDATA included) stays the real one:
    // DOVE_HOME comes first.
    let output = Command::new(env!("CARGO_BIN_EXE_flock"))
        .args(["guards", "backtest", "test-home-only", "--json", "--cwd"])
        .arg(&project)
        .env(dove_home::OVERRIDE, home.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    let found: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| panic!("{error}: {stdout}"));
    assert_eq!(found["guard"], "test-home-only", "{found}");
    assert_eq!(found["chats"], 1, "only the test home's chat: {found}");
    assert_eq!(found["hits"].as_array().map(Vec::len), Some(1), "{found}");
    assert_eq!(found["hits"][0]["session"], session.id.to_string(), "{found}");
}
