//! The `lsp` tool against a scripted server on in-process pipes.

use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

use dove_lsp::{ApplyEditRequest, Client, Event, path_to_uri};
use serde_json::{Value, json};

use super::*;
use crate::tools::testing::Harness;

fn read_message(reader: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("Content-Length:") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn write_message(writer: &mut impl Write, message: &Value) {
    let body = serde_json::to_vec(message).unwrap();
    let _ = write!(writer, "Content-Length: {}\r\n\r\n", body.len());
    let _ = writer.write_all(&body);
    let _ = writer.flush();
}

fn range(line: u32, start: u32, end: u32) -> Value {
    json!({ "start": { "line": line, "character": start }, "end": { "line": line, "character": end } })
}

/// A server that knows two files: `a.rs` uses `greet`, which `b.rs` defines.
fn serve(reader: impl Read, mut writer: impl Write, a: String, b: String) {
    let mut reader = BufReader::new(reader);
    while let Some(message) = read_message(&mut reader) {
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
        let result = match method {
            "initialize" => json!({ "capabilities": {
                "positionEncoding": "utf-8",
                "textDocumentSync": 1,
                "definitionProvider": true,
                "referencesProvider": true,
                "renameProvider": true,
                "hoverProvider": true,
                "codeActionProvider": true,
            }, "serverInfo": { "name": "fake" } }),
            "textDocument/definition" => json!([{ "uri": b, "range": range(0, 7, 12) }]),
            "textDocument/references" => json!([
                { "uri": b, "range": range(2, 4, 9) },
                { "uri": a, "range": range(1, 12, 17) },
                { "uri": b, "range": range(0, 7, 12) },
                { "uri": a, "range": range(0, 7, 12) },
            ]),
            "textDocument/hover" => {
                json!({ "contents": { "kind": "markdown", "value": "```rust\npub fn greet()\n```\n\n---\nSays hello." } })
            }
            "textDocument/rename" => {
                let new = message["params"]["newName"].as_str().unwrap_or_default().to_owned();
                json!({ "changes": {
                    a.clone(): [{ "range": range(0, 7, 12), "newText": new }, { "range": range(1, 12, 17), "newText": new }],
                    b.clone(): [{ "range": range(0, 7, 12), "newText": new }, { "range": range(2, 4, 9), "newText": new }],
                } })
            }
            "textDocument/codeAction" => json!([
                { "title": "Add a comment", "kind": "refactor", "edit": { "changes": { b.clone(): [{ "range": range(0, 0, 0), "newText": "// b\n" }] } } },
                { "title": "Fix it", "kind": "quickfix", "isPreferred": true, "command": { "title": "Fix it", "command": "fake.fix" } },
            ]),
            "workspace/executeCommand" => {
                // The edit comes as a request of the server's own, answered
                // before the command is.
                write_message(
                    &mut writer,
                    &json!({ "jsonrpc": "2.0", "id": 900, "method": "workspace/applyEdit", "params": {
                    "edit": { "changes": { a.clone(): [{ "range": range(0, 0, 0), "newText": "// fixed\n" }] } }
                } }),
                );
                let applied = loop {
                    let Some(answer) = read_message(&mut reader) else { return };
                    if answer.get("id") == Some(&json!(900)) {
                        break answer["result"]["applied"].as_bool().unwrap_or(false);
                    }
                };
                json!(applied)
            }
            _ => Value::Null,
        };
        write_message(&mut writer, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }
}

struct Fake {
    server: Server,
    capture: Arc<Mutex<Option<smol::channel::Sender<ApplyEditRequest>>>>,
    saved: Mutex<usize>,
}

impl Fake {
    fn start(root: &Path) -> Self {
        let (client_reads, server_writes) = std::io::pipe().unwrap();
        let (server_reads, client_writes) = std::io::pipe().unwrap();
        let a = path_to_uri(&root.join("a.rs")).as_str().to_owned();
        let b = path_to_uri(&root.join("b.rs")).as_str().to_owned();
        thread::spawn(move || serve(server_reads, server_writes, a, b));
        let (events, received) = smol::channel::unbounded();
        let client = Client::new("fake", client_reads, client_writes, events);
        let info = smol::block_on(client.initialize(root, None)).unwrap();
        let capture: Arc<Mutex<Option<smol::channel::Sender<ApplyEditRequest>>>> = Arc::default();
        let forward = capture.clone();
        thread::spawn(move || {
            while let Ok(event) = received.recv_blocking() {
                if let Event::ApplyEdit(request) = event
                    && let Some(capture) = forward.lock().unwrap().as_ref()
                {
                    let _ = capture.try_send(request);
                }
            }
        });
        Self { server: Server { id: 0, name: "fake".into(), client, info }, capture, saved: Mutex::new(0) }
    }
}

impl LspBackend for Fake {
    fn open(&self, path: &Path, _root: &Path) -> Result<Ready<OpenDoc>, String> {
        let text = util::normalize_to_lf(&std::fs::read_to_string(path).unwrap()).into_owned();
        Ok(Ready::Ready(OpenDoc::new(self.server.clone(), path.to_path_buf(), text, Box::new(|| {}))))
    }

    fn server(&self, _language: Language, _root: &Path) -> Result<Ready<Server>, String> {
        Ok(Ready::Ready(self.server.clone()))
    }

    fn saved(&self, _doc: &OpenDoc) {
        *self.saved.lock().unwrap() += 1;
    }

    fn published(&self, root: &Path) -> Published {
        let diagnostic = lsp::Diagnostic {
            range: lsp::Range::new(lsp::Position::new(1, 12), lsp::Position::new(1, 17)),
            severity: Some(lsp::DiagnosticSeverity::ERROR),
            code: Some(lsp::NumberOrString::String("E0425".into())),
            source: Some("rustc".into()),
            message: "cannot find function `greet`".into(),
            ..Default::default()
        };
        Published {
            generation: 1,
            files: vec![FileDiagnostics { path: root.join("a.rs"), server: "fake".into(), diagnostics: vec![diagnostic] }],
        }
    }

    fn capture_edits(&self, _server: &Server) -> EditCapture {
        let (sender, receiver) = smol::channel::unbounded();
        *self.capture.lock().unwrap() = Some(sender);
        let capture = self.capture.clone();
        EditCapture::new(receiver, Box::new(move || *capture.lock().unwrap() = None))
    }

    fn push(&self, _path: &Path, _root: &Path, _text: &str) -> Option<Pushed> {
        None
    }

    fn report(&self, _path: &Path, _root: &Path) -> Option<FileReport> {
        None
    }
}

const A: &str = "use b::greet;\r\nfn main() { greet(); }\r\n";
const B: &str = "pub fn greet() {}\nfn other() {\n    greet();\n}\n";

fn setup() -> (Harness, Fake) {
    let harness = Harness::new();
    harness.write_file("a.rs", A);
    harness.write_file("b.rs", B);
    let fake = Fake::start(&harness.root);
    (harness, fake)
}

fn call(harness: &Harness, fake: &Fake, args: Json) -> Result<ToolOutput, String> {
    let cx = harness.cx();
    let op = Op::parse(util::str_arg(&args, "op").unwrap()).unwrap();
    let mut call = Call::new(&args, &cx, fake);
    call.run(op, &args)
}

fn text(output: &ToolOutput) -> String {
    match output.content.first() {
        Some(dove_llm::Content::Text { text, .. }) => text.clone(),
        _ => String::new(),
    }
}

#[test]
fn definitions_and_references_read_as_file_line_text() {
    let (harness, fake) = setup();
    let output = call(&harness, &fake, json!({ "op": "definition", "path": "a.rs", "line": 2, "symbol": "greet" })).unwrap();
    assert_eq!(text(&output), "Definition of `greet`:\nb.rs:1: pub fn greet() {}");
    let output = call(&harness, &fake, json!({ "op": "references", "path": "a.rs", "line": 2, "symbol": "greet", "limit": 3 })).unwrap();
    assert_eq!(
        text(&output),
        "4 references to `greet` in 2 files (the declaration included) (first 3 shown; raise `limit` for more):\n\
         a.rs:1: use b::greet;\na.rs:2: fn main() { greet(); }\nb.rs:1: pub fn greet() {}"
    );
    let Some(ToolCard::Lsp(LspCard::References { symbol, server, total, files, refs })) = output.details.card else {
        panic!("no references card")
    };
    assert_eq!((symbol.as_str(), server.as_str(), total, files), ("greet", "fake", 4, 2));
    let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
    let rows: Vec<(String, u32, &str)> = refs.iter().map(|row| (name(&row.path), row.line, row.text.as_str())).collect();
    assert_eq!(
        rows,
        vec![
            ("a.rs".into(), 1, "use b::greet;"),
            ("a.rs".into(), 2, "fn main() { greet(); }"),
            ("b.rs".into(), 1, "pub fn greet() {}"),
            ("b.rs".into(), 3, "greet();"),
        ],
        "the card lists them all with their line's text"
    );
    let output = call(&harness, &fake, json!({ "op": "hover", "path": "a.rs", "line": 2, "symbol": "greet" })).unwrap();
    assert_eq!(text(&output), "```rust\npub fn greet()\n```\n\nSays hello.");
    // Off by one line: found on the next, with a note.
    let cx = harness.cx();
    let args = json!({ "op": "definition", "path": "a.rs", "line": 1, "symbol": "main" });
    let mut off = Call::new(&args, &cx, &fake);
    off.run(Op::Definition, &args).unwrap();
    assert_eq!(off.notes, ["`main` is on line 2, not 1."]);
}

#[test]
fn renames_edit_every_file_with_a_diff_each() {
    let (harness, fake) = setup();
    let output =
        call(&harness, &fake, json!({ "op": "rename", "path": "a.rs", "line": 2, "symbol": "greet", "new_name": "hello" })).unwrap();
    let body = text(&output);
    assert!(body.starts_with("Renamed `greet` to `hello`: 4 edits in 2 files.\na.rs · v"), "{body}");
    assert!(body.contains(": 2 edits (lines 1, 2)"), "{body}");
    // Line endings stay as they were.
    assert_eq!(harness.read_file("a.rs"), "use b::hello;\r\nfn main() { hello(); }\r\n");
    assert_eq!(harness.read_file("b.rs"), "pub fn hello() {}\nfn other() {\n    hello();\n}\n");
    let diff = output.details.diff.as_ref().unwrap();
    assert_eq!(diff.old_text.as_deref(), Some(A));
    assert_eq!(output.details.more_diffs.len(), 1);
    assert_eq!(output.details.more_diffs[0].new_text, harness.read_file("b.rs"));
    let Some(ToolCard::Lsp(LspCard::Rename { from, to, server, edits, files })) = &output.details.card else { panic!("no rename card") };
    assert_eq!((from.as_str(), to.as_str(), server.as_str(), *edits), ("greet", "hello", "fake", 4));
    let counts: Vec<(String, u32, u32, u32)> = files
        .iter()
        .map(|file| (file.path.file_name().unwrap().to_string_lossy().into_owned(), file.edits, file.added, file.removed))
        .collect();
    assert_eq!(counts, vec![("a.rs".into(), 2, 2, 2), ("b.rs".into(), 2, 2, 2)]);
    assert!(call(&harness, &fake, json!({ "op": "rename", "path": "a.rs", "line": 2, "symbol": "greet" })).is_err());
}

#[test]
fn code_actions_list_then_apply_through_edits_and_commands() {
    let (harness, fake) = setup();
    let args = json!({ "op": "code_actions", "path": "a.rs", "line": 2, "symbol": "greet" });
    let listed = call(&harness, &fake, args).unwrap();
    assert_eq!(
        text(&listed),
        "Code actions at a.rs:2 (apply one with `apply`: its number):\n1. Fix it (quickfix, preferred)\n2. Add a comment (refactor)"
    );
    // The command's edit arrives as the server's own request.
    let applied =
        call(&harness, &fake, json!({ "op": "code_actions", "path": "a.rs", "line": 2, "symbol": "greet", "apply": "1" })).unwrap();
    assert!(text(&applied).starts_with("Applied “Fix it”: 1 edit in 1 file."), "{}", text(&applied));
    assert!(harness.read_file("a.rs").starts_with("// fixed\r\nuse b::greet;"));
    let applied = call(&harness, &fake, json!({ "op": "code_actions", "path": "a.rs", "line": 3, "symbol": "greet", "apply": 2 })).unwrap();
    assert!(text(&applied).starts_with("Applied “Add a comment”"));
    assert!(harness.read_file("b.rs").starts_with("// b\npub fn greet"));
    assert!(call(&harness, &fake, json!({ "op": "code_actions", "path": "a.rs", "line": 3, "symbol": "greet", "apply": "9" })).is_err());
}

#[test]
fn diagnostics_save_then_list_by_line() {
    let (harness, fake) = setup();
    let output = call(&harness, &fake, json!({ "op": "diagnostics", "path": "a.rs" })).unwrap();
    assert_eq!(text(&output), "a.rs: 1 error, 0 warnings (fake):\na.rs:2 error[E0425] cannot find function `greet` (rustc)");
    let Some(ToolCard::Lsp(LspCard::Diagnostics { errors, warnings, rows, path, .. })) = &output.details.card else { panic!("no card") };
    assert_eq!((*errors, *warnings, path.as_deref().and_then(Path::file_name)), (1, 0, Some(std::ffi::OsStr::new("a.rs"))));
    assert_eq!(rows[0].severity, Severity::Error);
    assert_eq!(rows[0].message, "cannot find function `greet`");
    assert_eq!(rows[0].location.as_ref().map(|place| place.line), Some(2));
    assert_eq!(*fake.saved.lock().unwrap(), 1);
    let output = call(&harness, &fake, json!({ "op": "diagnostics", "path": "b.rs" })).unwrap();
    assert_eq!(
        text(&output),
        "b.rs: no problems (fake).\n1 error in other files, first a.rs:2 error[E0425] cannot find function `greet` (rustc) (`diagnostics` without a path lists them)."
    );
}

/// The CLI's own rust-analyzer on a small crate: `cargo test -p dove-agent
/// live_rust_analyzer -- --ignored --nocapture` with rust-analyzer on PATH.
#[test]
#[ignore = "starts rust-analyzer"]
fn live_rust_analyzer() {
    let harness = Harness::new();
    harness.write_file("Cargo.toml", "[package]\nname = \"live\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    harness.write_file(
        "src/main.rs",
        "mod util;\n\nfn main() {\n    let total = util::double(2) + util::double(3);\n    println!(\"{total}\");\n}\n",
    );
    harness.write_file("src/util.rs", "pub fn double(value: u32) -> u32 {\n    value * 2\n}\n");
    let run = |args: Json| {
        let output = harness.run(&LspTool, args.clone());
        println!("{args}\n{}\n", harness.text(&output));
        output
    };
    let output = run(json!({ "op": "definition", "path": "src/main.rs", "line": 4, "symbol": "double", "timeout": 180 }));
    assert!(harness.text(&output).contains("src/util.rs:1"), "{}", harness.text(&output));
    let output = run(json!({ "op": "references", "path": "src/util.rs", "line": 1, "symbol": "double" }));
    assert!(harness.text(&output).contains("3 references"), "{}", harness.text(&output));
    run(json!({ "op": "hover", "path": "src/main.rs", "line": 4, "symbol": "total" }));
    run(json!({ "op": "symbols", "path": "src/main.rs" }));
    run(json!({ "op": "workspace_symbols", "query": "double" }));
    let output = run(json!({ "op": "rename", "path": "src/main.rs", "line": 4, "symbol": "total", "new_name": "sum" }));
    assert!(harness.read_file("src/main.rs").contains("let sum = "), "{}", harness.text(&output));
    harness.write_file("src/util.rs", "pub fn double(value: u32) -> u32 {\n    valu * 2\n}\n");
    let output = run(json!({ "op": "diagnostics", "path": "src/util.rs", "timeout": 180 }));
    assert!(harness.text(&output).contains("src/util.rs:2 error"), "{}", harness.text(&output));
    run(json!({ "op": "code_actions", "path": "src/util.rs", "line": 2, "symbol": "valu" }));
    let output = run(json!({ "op": "code_actions", "path": "src/util.rs", "line": 2, "symbol": "valu", "apply": "1" }));
    assert!(harness.read_file("src/util.rs").contains("    value * 2"), "{}", harness.text(&output));
    run(json!({ "op": "diagnostics", "timeout": 180 }));
}

/// `diagnostics` on a real project after a typo, with no model: the CLI's
/// own rust-analyzer in `DOVE_LSP_LIVE_ROOT`, on `DOVE_LSP_LIVE_FILE`
/// (relative), replacing `DOVE_LSP_LIVE_FROM` with `DOVE_LSP_LIVE_TO` and
/// putting it back after. `DOVE_LSP_LIVE_TOOLCHAIN` is the toolchain
/// rust-analyzer's `cargo check` runs with (unset: the default one).
#[test]
#[ignore = "starts rust-analyzer on a real project"]
fn live_project_diagnostics() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let (root, file) = (std::path::PathBuf::from(var("DOVE_LSP_LIVE_ROOT")), var("DOVE_LSP_LIVE_FILE"));
    // SAFETY: set before any thread of this test starts a process.
    unsafe {
        match std::env::var("DOVE_LSP_LIVE_TOOLCHAIN") {
            Ok(toolchain) => std::env::set_var("RUSTUP_TOOLCHAIN", toolchain),
            Err(_) => std::env::remove_var("RUSTUP_TOOLCHAIN"),
        }
        // Where that check builds (`DOVE_LSP_LIVE_TARGET`), to keep it apart.
        if let Ok(dir) = std::env::var("DOVE_LSP_LIVE_TARGET") {
            std::env::set_var("CARGO_TARGET_DIR", dir);
        }
    }
    let path = root.join(&file);
    let before = std::fs::read_to_string(&path).unwrap();
    let broken = before.replacen(&var("DOVE_LSP_LIVE_FROM"), &var("DOVE_LSP_LIVE_TO"), 1);
    assert_ne!(before, broken, "nothing to replace");
    std::fs::write(&path, &broken).unwrap();
    let harness = Harness::new();
    let cx = ToolCx { cwd: &root, ..harness.cx() };
    let output = LspTool.run(json!({ "op": "diagnostics", "path": file, "timeout": 600 }), &cx);
    std::fs::write(&path, &before).unwrap();
    println!("{}", harness.text(&output));
}

#[test]
fn workspace_edit_and_resource_ops_enforce_owns_boundary() {
    let (mut harness, fake) = setup();
    harness.owns = vec!["a.rs".into()];

    // Cross-file rename tries to edit both `a.rs` (owned) and `b.rs` (not owned):
    // must fail BEFORE mutating either file on disk.
    let err = call(&harness, &fake, json!({ "op": "rename", "path": "a.rs", "line": 2, "symbol": "greet", "new_name": "hello" }))
        .expect_err("rename touching unowned b.rs must fail");
    assert!(err.contains("Ownership boundary violation:"), "{err}");
    assert_eq!(harness.read_file("a.rs"), A, "owned file must remain untouched when workspace edit fails owns check");
    assert_eq!(harness.read_file("b.rs"), B, "unowned file must remain untouched");

    // ResourceOps: Create, Rename (old & new), and Delete all enforce `owns`.
    let cx = harness.cx();
    let owned_uri = path_to_uri(&harness.path("a.rs"));
    let owned_new_uri = path_to_uri(&harness.path("a.rs"));
    let unowned_uri = path_to_uri(&harness.path("b.rs"));

    assert!(
        check_resource_op_owns(
            &cx,
            &lsp::ResourceOp::Create(lsp::CreateFile { uri: owned_uri.clone(), options: None, annotation_id: None })
        )
        .is_ok()
    );
    assert!(
        check_resource_op_owns(
            &cx,
            &lsp::ResourceOp::Create(lsp::CreateFile { uri: unowned_uri.clone(), options: None, annotation_id: None })
        )
        .unwrap_err()
        .contains("Ownership boundary violation:")
    );
    assert!(
        check_resource_op_owns(
            &cx,
            &lsp::ResourceOp::Rename(lsp::RenameFile {
                old_uri: owned_uri.clone(),
                new_uri: unowned_uri.clone(),
                options: None,
                annotation_id: None
            })
        )
        .unwrap_err()
        .contains("Ownership boundary violation:")
    );
    assert!(
        check_resource_op_owns(
            &cx,
            &lsp::ResourceOp::Rename(lsp::RenameFile {
                old_uri: unowned_uri.clone(),
                new_uri: owned_new_uri,
                options: None,
                annotation_id: None
            })
        )
        .unwrap_err()
        .contains("Ownership boundary violation:")
    );
    assert!(
        check_resource_op_owns(&cx, &lsp::ResourceOp::Delete(lsp::DeleteFile { uri: unowned_uri, options: None }))
            .unwrap_err()
            .contains("Ownership boundary violation:")
    );
    assert!(check_resource_op_owns(&cx, &lsp::ResourceOp::Delete(lsp::DeleteFile { uri: owned_uri, options: None })).is_ok());
}
