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

    let patches = scratch.join("binary").join("patches");
    let config = Config {
        workers: Some(1),
        worker_program: Some(std::env::current_exe().unwrap()),
        patch_output: Some(patches.clone()),
        ..Config::default()
    };
    let engine = Engine::new(scratch.join("binary"), config);
    let store = dove_binary::paths::store(&scratch.join("binary"));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(run(&engine, project, outside, patches, store));
    drop(engine);
    let _ = fs::remove_dir_all(&scratch);
    println!("engine: ok");
}

async fn run(engine: &Engine, project: PathBuf, outside: PathBuf, patches: PathBuf, store: PathBuf) {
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

    // The emulator reports which of the function's own instructions ran,
    // how often, and the jumps taken (dove's coverage patch).
    let ran = view
        .call("emulate_function", json!({"binary_id": binary_id, "name": "adjust_sample", "args": [2], "coverage": true}))
        .await
        .expect("emulate_function");
    let coverage = &ran["coverage"];
    let visited = coverage["instructions"].as_array().unwrap_or_else(|| panic!("no coverage in {ran:#}"));
    assert!(visited.iter().any(|row| row["at"] == "0x180001000"), "the entry ran: {ran:#}");
    assert!(visited.iter().all(|row| row["count"].as_u64().is_some_and(|count| count >= 1)), "{ran:#}");
    assert!(visited.windows(2).all(|pair| pair[0]["at"].as_str() < pair[1]["at"].as_str()), "ascending: {ran:#}");
    assert_eq!(coverage["truncated"], false, "{ran:#}");
    assert!(coverage["jumps"].as_array().is_some_and(|jumps| !jumps.is_empty()), "a switch jumps: {ran:#}");
    let plain = view
        .call("emulate_function", json!({"binary_id": binary_id, "name": "adjust_sample", "args": [2]}))
        .await
        .expect("emulate_function");
    assert!(plain.get("coverage").is_none(), "off unless asked: {plain:#}");

    // An annotation set its first writer is still making (`v1`, its `log`
    // not yet) reads as no annotations (dove's patch), not as a refusal.
    let set = store.join("objects").join(&binary_id[..2]).join(&binary_id).join("annotations").join("v1");
    let made = set.parent().is_some_and(|annotations| !annotations.exists());
    fs::create_dir_all(&set).unwrap();
    let types = view.call("types", json!({"binary_id": binary_id})).await.expect("types while a set is made");
    assert!(types["status"] != "failed", "{types:#}");
    fs::remove_dir(&set).unwrap();
    if made {
        fs::remove_dir(set.parent().unwrap()).unwrap();
    }
    // Before a type is stored, the built-in library is the binary's own
    // platform's (dove's patch): Windows' for a DLL.
    let builtin = view.call("types", json!({"binary_id": binary_id, "builtin": true, "name": "DWORD"})).await.expect("built-in types");
    assert_eq!(builtin["platform"], "windows", "{builtin:#}");
    assert_eq!(builtin["total"], 1, "{builtin:#}");

    // A patched copy: written into the engine's patch folder, the original
    // untouched.
    let applied = view
        .call(
            "patch",
            json!({"binary_id": binary_id, "set": "dove-test", "ops": [{"kind": "assemble", "address": "0x180001000", "text": "nop"}]}),
        )
        .await
        .expect("patch");
    assert_eq!(applied["status"], "applied", "{applied:#}");
    let offset = applied["added"][0]["file_offset"].as_str().and_then(|text| u64::from_str_radix(text.trim_start_matches("0x"), 16).ok());
    let offset = offset.unwrap_or_else(|| panic!("no file offset in {applied:#}")) as usize;
    // Where the user saves it, through the engine; never over a file.
    let out = patches.parent().unwrap().join("saved").join("switch-patched.dll");
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    let written = engine.write_patched_copy(Some(&project), &binary_id, "dove-test", &out).await.expect("the patched copy is written");
    let copy = fs::read(&out).unwrap_or_else(|error| panic!("no patched copy ({error}): {written:#}"));
    assert_eq!(copy[offset], 0x90, "the copy has the nop: {written:#}");
    assert_ne!(FIXTURE[offset], 0x90, "the original had another instruction there");
    assert_eq!(copy.len(), FIXTURE.len());
    assert_eq!(fs::read(project.join("switch.dll")).unwrap(), FIXTURE, "the original never changes");
    let again = engine.write_patched_copy(Some(&project), &binary_id, "dove-test", &out).await;
    assert!(
        again.is_err() || again.as_ref().is_ok_and(|answer| answer["status"] != "complete"),
        "an existing file is never replaced: {again:?}"
    );
    assert_eq!(fs::read(&out).unwrap(), copy);
    // Zword's own patch_write writes only into the engine's patch folder.
    let confined = view.call("patch_write", json!({"binary_id": binary_id, "set": "dove-test", "out": "switch-patched.dll"})).await;
    if cfg!(windows) {
        // Off on Windows until Zword qualifies its handle-relative writer.
        assert!(confined.is_err(), "{confined:?}");
    } else {
        let confined = confined.expect("patch_write");
        assert!(confined["status"] != "unsupported", "{confined:#}");
        assert_eq!(fs::read(patches.join("switch-patched.dll")).unwrap(), copy);
    }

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
