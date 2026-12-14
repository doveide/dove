//! The engine end to end: a server in this process, the analysis in worker
//! processes (this test executable started again with dove's worker
//! switch, as dove.exe is), the Binary view's client and an agent's
//! compact connection. No test harness: the workers re-enter `main`.

use std::{fs, path::PathBuf};

use dove_binary::{CallError, Client, Config, Engine, Tools};
use rmcp::{ServiceExt, model::CallToolRequestParams};
use serde_json::{Value, json};

const FIXTURE: &[u8] = include_bytes!("fixtures/switch-O0.dll");

fn main() {
    // A worker the pool started.
    dove_binary::worker::run_if_asked();

    let scratch = std::env::temp_dir().join(format!("dove-binary-engine-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    let project = scratch.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("switch.dll"), FIXTURE).unwrap();
    let outside = scratch.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("elsewhere.dll"), FIXTURE).unwrap();

    let config = Config { workers: Some(1), worker_program: Some(std::env::current_exe().unwrap()), ..Config::default() };
    let engine = Engine::new(scratch.join("binary"), config);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(run(&engine, project, outside));
    drop(engine);
    let _ = fs::remove_dir_all(&scratch);
    println!("engine: ok");
}

async fn run(engine: &Engine, project: PathBuf, outside: PathBuf) {
    let view = Client::connect(engine, Some(&project)).await.expect("the Binary view connects");

    // A file of the project, by its path in the project.
    let functions = view.call("list_functions", json!({"path": "switch.dll"})).await.expect("list_functions");
    let rows = functions["functions"].as_array().unwrap_or_else(|| panic!("no functions in {functions:#}"));
    let adjust = rows.iter().find(|row| row["name"] == "adjust_sample").unwrap_or_else(|| panic!("adjust_sample is not in {functions:#}"));
    assert_eq!(adjust["address"], "0x180001000", "{adjust:#}");
    let binary_id = functions["binary_id"].as_str().unwrap_or_else(|| panic!("no binary_id in {functions:#}")).to_owned();

    let decompiled = view.call("decompile", json!({"binary_id": binary_id, "name": "adjust_sample"})).await.expect("decompile");
    let text = decompiled.to_string();
    assert!(text.contains("adjust_sample") && text.contains("switch"), "{decompiled:#}");

    // An answer that finds nothing is still an answer; a file outside the
    // import roots is refused with Zword's failure document.
    let missing = view.call("decompile", json!({"binary_id": binary_id, "name": "no_such_function"})).await.expect("an answer");
    assert_eq!(missing["status"], "not_found", "{missing:#}");
    let elsewhere = outside.join("elsewhere.dll");
    let refused = view.call("list_functions", json!({"path": elsewhere})).await.unwrap_err();
    assert!(matches!(&refused, CallError::Failed(document) if document["status"] == "failed"), "{refused:?}");

    // Copied into the inbox, a file from elsewhere opens.
    let staged = dove_binary::stage::stage(&engine.inbox(), &elsewhere).unwrap();
    let inbox = view.call("list_functions", json!({"path": staged.path()})).await.expect("a staged copy opens");
    assert_eq!(inbox["binary_id"], binary_id.as_str(), "the same bytes are the same binary");
    drop(staged);

    // An agent: the compact catalog, and the binary the view opened.
    let stream = engine.connect(Some(&project), Tools::Compact).await.expect("an agent connects");
    let agent = ().serve(stream).await.expect("the agent's session starts");
    let tools = agent.peer().list_all_tools().await.expect("tools/list");
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    for name in ["decompile", "list_functions", "discover_tools", "invoke_tool"] {
        assert!(names.contains(&name), "{name} is not in {names:?}");
    }
    assert!(!names.contains(&"list_classes"), "the compact catalog lists every tool: {names:?}");
    let params = CallToolRequestParams::new("function_at")
        .with_arguments(json!({"binary_id": binary_id, "address": "0x180001030"}).as_object().unwrap().clone());
    let reply = agent.peer().call_tool(params).await.expect("function_at");
    let reply: Value = serde_json::to_value(&reply).unwrap();
    assert!(reply["isError"] != true, "{reply:#}");
    assert!(reply.to_string().contains("adjust_sample"), "{reply:#}");
    agent.cancel().await.unwrap();
}
