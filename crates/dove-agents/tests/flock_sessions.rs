//! End-to-end CLI tests for `flock sessions scan|import|list|export|restore`
//! across Pi, Claude Code, Codex, OpenCode, and `DOVE_EXTRA_SESSION_DIRS` under
//! an isolated `DOVE_HOME`.

use std::{fs, path::Path, process::Command};

fn flock_cmd(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_flock"));
    cmd.env(dove_home::OVERRIDE, home);
    for var in
        ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "OPENCODE_DATA", "OPENCODE_DB", "XDG_DATA_HOME", "DOVE_EXTRA_SESSION_DIRS", "DOVE_PROFILE"]
    {
        cmd.env_remove(var);
    }
    cmd
}

fn run_json(home: &Path, args: &[&str]) -> serde_json::Value {
    let out = flock_cmd(home).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "args={args:?}\nstdout={stdout}\nstderr={stderr}");
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("invalid json ({e}): {stdout}"))
}

fn write_file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[test]
fn flock_sessions_scan_import_list_export_and_restore_all_sources() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("work").join("demo-app");
    fs::create_dir_all(&project).unwrap();
    let cwd_json = serde_json::to_string(&project.to_string_lossy().to_string()).unwrap();

    // 1. Pi session
    write_file(
        &home.path().join(".pi/agent/sessions/--work-demo-app--/2026-12-10_pi1.jsonl"),
        &format!(
            concat!(
                r#"{{"type":"session","version":3,"id":"pi-1","timestamp":"2026-12-10T10:00:00Z","cwd":{cwd}}}"#,
                "\n",
                r#"{{"type":"message","id":"m1","parentId":null,"timestamp":"2026-12-10T10:00:01Z","message":{{"role":"user","content":"Hello from Pi"}}}}"#,
                "\n",
                r#"{{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-12-10T10:00:02Z","message":{{"role":"assistant","provider":"anthropic","model":"claude-sonnet-4-5","content":[{{"type":"text","text":"Hi Pi user!"}}],"stopReason":"stop"}}}}"#,
                "\n",
            ),
            cwd = cwd_json
        ),
    );

    // 2. Extra custom Pi-compatible session directory via DOVE_EXTRA_SESSION_DIRS
    let extra_dir = home.path().join("custom-sessions");
    write_file(
        &extra_dir.join("-work-demo-app/2026-12-11_extra1.jsonl"),
        &format!(
            concat!(
                r#"{{"type":"session","version":3,"id":"extra-1","timestamp":"2026-12-11T10:00:00Z","cwd":{cwd}}}"#,
                "\n",
                r#"{{"type":"title","v":1,"title":"Custom dir build fix","source":"auto"}}"#,
                "\n",
                r#"{{"type":"message","id":"m1","parentId":null,"timestamp":"2026-12-11T10:00:01Z","message":{{"role":"user","content":"Fix the custom build"}}}}"#,
                "\n",
                r#"{{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-12-11T10:00:02Z","message":{{"role":"assistant","provider":"openai","model":"gpt-5","content":[{{"type":"text","text":"Fixed."}}],"stopReason":"stop"}}}}"#,
                "\n",
            ),
            cwd = cwd_json
        ),
    );

    // 3. Claude Code session
    write_file(
        &home.path().join(".claude/projects/-work-demo-app/cl-1.jsonl"),
        &format!(
            concat!(
                r#"{{"type":"custom-title","customTitle":"Claude refactor","sessionId":"cl-1"}}"#,
                "\n",
                r#"{{"type":"user","uuid":"u1","parentUuid":null,"sessionId":"cl-1","cwd":{cwd},"timestamp":"2026-12-12T10:00:00Z","message":{{"role":"user","content":"Refactor utils"}}}}"#,
                "\n",
                r#"{{"type":"assistant","uuid":"a1","parentUuid":"u1","sessionId":"cl-1","cwd":{cwd},"timestamp":"2026-12-12T10:00:01Z","message":{{"id":"msg_1","role":"assistant","model":"claude-opus-4-6","content":[{{"type":"text","text":"Refactored."}}],"stop_reason":"end_turn"}}}}"#,
                "\n",
            ),
            cwd = cwd_json
        ),
    );

    // 4. Codex session
    write_file(
        &home.path().join(".codex/sessions/2026/12/13/rollout-cx1.jsonl"),
        &format!(
            concat!(
                r#"{{"timestamp":"2026-12-13T10:00:00Z","type":"session_meta","payload":{{"id":"cx-1","cwd":{cwd},"model_provider":"openai","timestamp":"2026-12-13T10:00:00Z"}}}}"#,
                "\n",
                r#"{{"timestamp":"2026-12-13T10:00:01Z","type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"Write codex test"}}]}}}}"#,
                "\n",
                r#"{{"timestamp":"2026-12-13T10:00:02Z","type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"Test written."}}]}}}}"#,
                "\n",
            ),
            cwd = cwd_json
        ),
    );

    // 5. OpenCode session (legacy JSON storage under ~/.local/share/opencode/storage/)
    let oc_storage = home.path().join(".local/share/opencode/storage");
    write_file(
        &oc_storage.join("session/proj1/oc-1.json"),
        &format!(
            r#"{{"id":"oc-1","directory":{cwd},"title":"OpenCode feature","time":{{"created":1765700000000,"updated":1765700005000}}}}"#,
            cwd = cwd_json
        ),
    );
    write_file(&oc_storage.join("message/oc-1/m1.json"), r#"{"id":"m1","role":"user","time":{"created":1765700001000}}"#);
    write_file(
        &oc_storage.join("part/m1/pt1.json"),
        r#"{"id":"pt1","type":"text","text":"Ship OpenCode import","time":{"start":1765700001000}}"#,
    );
    write_file(
        &oc_storage.join("message/oc-1/m2.json"),
        r#"{"id":"m2","role":"assistant","providerID":"openai","modelID":"gpt-5","time":{"created":1765700002000}}"#,
    );
    write_file(&oc_storage.join("part/m2/pt2.json"), r#"{"id":"pt2","type":"text","text":"Shipped.","time":{"start":1765700002000}}"#);

    let run_with_extra = |args: &[&str]| -> serde_json::Value {
        let out = flock_cmd(home.path()).env("DOVE_EXTRA_SESSION_DIRS", &extra_dir).args(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("invalid json ({e}): {stdout}"))
    };

    // Scan finds all 5 external sessions (4 built-in + 1 from DOVE_EXTRA_SESSION_DIRS) as `new`.
    let scan = run_with_extra(&["sessions", "scan", "--json"]);
    let discovered = scan["sessions"].as_array().unwrap();
    assert_eq!(discovered.len(), 5, "expected all 5 sessions: {scan}");

    // Import all 5 into Dove.
    let imported = run_with_extra(&["sessions", "import", "--json"]);
    assert_eq!(imported["imported"], 5, "{imported}");
    assert_eq!(imported["failed"], 0, "{imported}");
    assert!(imported["backupPath"].is_string(), "auto pre-import backup created");

    // Re-importing is idempotent (0 new imports).
    let reimport = run_with_extra(&["sessions", "import", "--json"]);
    assert_eq!(reimport["imported"], 0, "{reimport}");

    // `flock sessions list` shows all 5 sessions with their source tags.
    let listed = run_json(home.path(), &["sessions", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 5, "{listed}");

    // Export portable JSONL bundle and restore into a brand-new isolated Dove home.
    let bundle_path = home.path().join("backup.dove-sessions.jsonl");
    let bundle_str = bundle_path.to_string_lossy().to_string();
    let exported = run_json(home.path(), &["sessions", "export", &bundle_str, "--json"]);
    assert_eq!(exported["sessions"], 5, "{exported}");
    assert_eq!(exported["format"], "jsonl");

    let home2 = tempfile::tempdir().unwrap();
    let restored = run_json(home2.path(), &["sessions", "restore", &bundle_str, "--json"]);
    assert_eq!(restored["imported"], 5, "{restored}");
    let listed2 = run_json(home2.path(), &["sessions", "list", "--json"]);
    assert_eq!(listed2.as_array().unwrap().len(), 5, "{listed2}");
}
