//! Guards, piece by piece: the file format, the
//! sources, the streaming matchers, the detectors, the ladder, the judge's
//! verdict and the stats.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agent_model::{Detector, Diff, GuardAnswer, GuardKind, GuardOrigin, GuardResponse, GuardSource, GuardStream, GuardTrigger};
use serde_json::json;

use super::{
    Sample,
    behaviour::{Behaviour, Planned, Ran},
    engine::{Act, GuardBook, Guards},
    judge,
    load::{GuardSettings, catalog, flow_guards, set_enabled, set_pack_enabled},
    matcher::{Compiled, StreamScan, compile_condition},
    parse_guard,
    spec::{InterruptMode, Repeat},
    stream_args::{ArgEvent, decode_all},
    test,
};

fn source(origin: GuardOrigin) -> GuardSource {
    GuardSource { origin, pack: None, path: None }
}

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("dove-guards-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ===== the file format =====

#[test]
fn a_guard_file_reads_as_it_is() {
    let text = "---\ndescription: No box leaks\ncondition: [\"Box::leak\", \"*.rs\"]\nscope: \"text, tool:bash\"\ninterruptMode: prose-only\nagents: [Main, worker]\n---\nNever leak boxes.\n";
    let guard = parse_guard("no-box-leak", text, source(GuardOrigin::Project)).unwrap();
    assert_eq!(guard.kind, GuardKind::Pattern);
    assert_eq!(guard.condition, ["Box::leak"]);
    // A condition that is a file glob scopes edit/write to it.
    assert_eq!(guard.scope, ["text", "tool:bash", "tool:edit(*.rs)", "tool:write(*.rs)"]);
    assert_eq!(guard.interrupt_mode, InterruptMode::ProseOnly);
    assert_eq!(guard.roles, ["main", "worker"]);
    assert_eq!(guard.repeat, Repeat::Turn, "the default repeat mode");
    assert_eq!(guard.ladder, [GuardResponse::Rewind, GuardResponse::Pause]);
    assert_eq!(guard.message, "Never leak boxes.");
    assert_eq!(guard.description, "No box leaks");
}

#[test]
fn a_glob_only_condition_matches_everything_on_those_files() {
    let guard = parse_guard("rs", "---\ncondition: \"*.rs\"\n---\nRust rules.\n", source(GuardOrigin::Project)).unwrap();
    assert_eq!(guard.condition, [".*"]);
}

#[test]
fn dove_fields_parse() {
    let text = "---\nkind: behaviour\ndetector: same-failure\nthreshold: 4\nladder: nudge, nudge, pause\nrepeat: gap:5\nmodels: [\"*deepseek*\"]\nnodes: worker\nenabled: false\n---\nStop retrying.\n";
    let guard = parse_guard("retry", text, source(GuardOrigin::Project)).unwrap();
    assert_eq!(guard.kind, GuardKind::Behaviour);
    assert_eq!(guard.detector, Some(Detector::SameFailure));
    assert_eq!(guard.threshold, 4);
    assert_eq!(guard.ladder, [GuardResponse::Nudge, GuardResponse::Nudge, GuardResponse::Pause]);
    assert_eq!(guard.repeat, Repeat::Gap(5));
    assert_eq!(guard.models, ["*deepseek*"]);
    assert_eq!(guard.nodes, ["worker"]);
    assert!(!guard.default_enabled);
    // And back to text.
    let again = parse_guard("retry", &super::guard_file_text(&guard), source(GuardOrigin::Project)).unwrap();
    assert_eq!(again, guard);
}

#[test]
fn a_judge_guard_needs_a_rule_and_a_prefilter() {
    let missing = parse_guard("j", "---\nkind: judge\nscope: tool:bash\n---\nNo.\n", source(GuardOrigin::Project));
    assert!(missing.unwrap_err().contains("`judge` rule"));
    let unbounded = parse_guard("j", "---\njudge: never drop production tables\n---\nNo.\n", source(GuardOrigin::Project));
    assert!(unbounded.unwrap_err().contains("pre-filter"));
    let guard =
        parse_guard("j", "---\njudge: never drop production tables\nscope: tool:bash\n---\nNo.\n", source(GuardOrigin::Project)).unwrap();
    assert_eq!(guard.kind, GuardKind::Judge);
}

#[test]
fn bad_guards_say_why() {
    let cases = [
        ("---\ndescription: x\n---\nNo.\n", "needs a `condition`"),
        ("---\ncondition: x\nladder: [nudge, shout]\n---\nNo.\n", "unknown step `shout`"),
        ("---\ncondition: x\nrepeat: sometimes\n---\nNo.\n", "`repeat`"),
        ("---\ncondition: x\ninterruptMode: maybe\n---\nNo.\n", "`interruptMode`"),
        ("---\ncondition: x\n---\n", "no message"),
        ("---\ncondition: [x\n---\nNo.\n", "isn't valid YAML"),
        ("---\ncondition: x\nNo closing\n", "no closing"),
    ];
    for (text, why) in cases {
        let error = parse_guard("g", text, source(GuardOrigin::Project)).unwrap_err();
        assert!(error.contains(why), "{text:?}: {error}");
    }
}

// ===== sources =====

#[test]
fn the_catalog_has_packs_and_files_and_reports_problems() {
    let tmp = Tmp::new("catalog");
    let cwd = tmp.0.join("project");
    let agent_dir = tmp.0.join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    tmp.write("project/.dove/guards/no-unwrap.md", "---\ncondition: 'unwrap\\(\\)'\n---\nNo unwrap.\n");
    tmp.write(".dove/guards/no-todo.md", "---\ncondition: TODO\n---\nFinish.\n");
    // Same id as the project's: the nearer one wins, the other is reported.
    tmp.write(".dove/guards/no-unwrap.md", "---\ncondition: unwrap\n---\nNo.\n");
    tmp.write("agent/guards/broken.md", "---\ncondition: '(?!x)y'\n---\nNo.\n");
    tmp.write("agent/guards/mine.md", "---\ncondition: mine\n---\nMine.\n");
    let found = catalog(&cwd, &agent_dir);
    let id = |id: &str| found.guards.iter().find(|guard| &*guard.id == id).cloned();
    assert_eq!(id("no-unwrap").unwrap().source.origin, GuardOrigin::Project);
    assert_eq!(id("no-todo").unwrap().source.origin, GuardOrigin::Project);
    assert_eq!(id("mine").unwrap().source.origin, GuardOrigin::Personal);
    assert!(id("builtin/same-call").is_some_and(|guard| guard.enabled));
    assert!(id("broken").is_none());
    let errors: Vec<String> = found.problems.iter().map(|problem| problem.error.clone()).collect();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors.iter().any(|error| error.contains("same id")));
    assert!(errors.iter().any(|error| error.contains("look-around")));
    assert_eq!(found.packs.iter().map(|pack| &*pack.id).collect::<Vec<_>>(), ["builtin", "deepseek", "tool-text", "live-share"]);
    assert!(found.packs[0].guards.iter().any(|guard| &**guard == "builtin/same-call"));
}

#[test]
fn settings_turn_guards_and_packs_on_and_off() {
    let tmp = Tmp::new("settings");
    let cwd = tmp.0.join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(tmp.0.join("config.json"), "{\"thinking\": \"high\"}").unwrap();
    set_enabled(&tmp.0, "builtin/reread", false).unwrap();
    set_pack_enabled(&tmp.0, "deepseek", false).unwrap();
    let found = catalog(&cwd, &tmp.0);
    let on = |id: &str| found.guards.iter().find(|guard| &*guard.id == id).unwrap().enabled;
    assert!(!on("builtin/reread"));
    assert!(on("builtin/same-call"));
    assert!(!on("deepseek/repeat-call"));
    set_enabled(&tmp.0, "deepseek/repeat-call", true).unwrap();
    assert!(catalog(&cwd, &tmp.0).guards.iter().any(|guard| &*guard.id == "deepseek/repeat-call" && guard.enabled));
    let (resolved, _) = dove_config::agent::load_resolved_agent_values(&tmp.0);
    assert_eq!(resolved[dove_config::agent::keys::EFFORT], "high", "other settings are kept");
    assert!(tmp.0.join("config.json.bak").exists(), "legacy config.json backed up");
    assert!(set_pack_enabled(&tmp.0, "nope", true).is_err());
}

#[test]
fn a_teammate_without_an_agent_is_not_sent_to_ask_agent() {
    use crate::team::{
        predict::Region,
        state::{Overlap, Person},
    };
    let overlap = |regions: Vec<Region>| Overlap {
        path: "src/api.rs".into(),
        person: Person { id: "peer-1".into(), name: "Alice".into(), handle: "alice".into() },
        agent: None,
        task: None,
        regions,
        their_hash: 7,
    };
    let region = Region { ours: 39..52, theirs: 40..41, ours_text: "mine\n".into(), theirs_text: "theirs\n".into() };
    let text = super::team::correction(&overlap(vec![region]), false);
    assert!(!text.contains("Agree with"), "a teammate with no agent must not be sent to ask_agent: {text}");
    assert!(text.contains("has no agent running") && text.contains("tell the user"), "{text}");
    let whole = super::team::correction(&overlap(Vec::new()), false);
    assert!(!whole.contains("Agree with"), "a teammate with no agent must not be sent to ask_agent: {whole}");
    assert!(whole.contains("tell the user what Alice changed in src/api.rs"), "{whole}");
}

#[test]
fn the_team_guard_rewinds_unless_the_user_asked_to_be_asked_first() {
    let tmp = Tmp::new("team-ask-first");
    let ladder = |found: &super::Catalog| {
        let guard = found.guards.iter().find(|guard| &*guard.id == "live-share/teammate-overlap").expect("the team guard");
        assert!(guard.enabled, "on by default");
        guard.ladder.clone()
    };
    assert_eq!(ladder(&catalog(&tmp.0, &tmp.0)), [GuardResponse::Rewind, GuardResponse::Pause]);
    super::set_team_ask_first(&tmp.0, true).unwrap();
    assert!(super::team_ask_first(&tmp.0));
    assert_eq!(ladder(&catalog(&tmp.0, &tmp.0)), [GuardResponse::Pause]);
}

#[test]
fn a_flow_turns_guards_on_by_id_or_inline() {
    let tmp = Tmp::new("flow");
    let found = catalog(&tmp.0, &tmp.0);
    let refs = [
        dove_flow::GuardRef::Id("builtin/reread".into()),
        dove_flow::GuardRef::Inline { name: "no-drop".into(), text: "---\ncondition: DROP TABLE\n---\nNever.\n".into() },
        dove_flow::GuardRef::Id("ghost".into()),
    ];
    let (guards, problems) = flow_guards(&refs, &found);
    assert_eq!(guards.iter().map(|guard| &*guard.id).collect::<Vec<_>>(), ["builtin/reread", "no-drop"]);
    assert_eq!(guards[1].source.origin, GuardOrigin::Flow);
    assert_eq!(problems.len(), 1);
}

// ===== tool arguments =====

#[test]
fn arguments_decode_once_whatever_the_chunks() {
    let json = json!({ "command": "echo \"hi\"\n\u{1F600} \\ done" }).to_string();
    let whole = decode_all("bash", &json);
    let mut stream = super::stream_args::ArgStream::new("bash");
    let mut pieces = Vec::new();
    for ch in json.chars() {
        stream.push(&ch.to_string(), &mut pieces);
    }
    let text = |events: &[ArgEvent]| -> String {
        events.iter().filter_map(|event| if let ArgEvent::Text(text) = event { Some(text.as_str()) } else { None }).collect()
    };
    assert_eq!(text(&whole), "echo \"hi\"\n\u{1F600} \\ done");
    assert_eq!(text(&pieces), text(&whole));
    // Escaped surrogate pairs too.
    let escaped = r#"{"command":"a\ud83d\ude00b"}"#;
    assert_eq!(text(&decode_all("bash", escaped)), "a\u{1F600}b");
}

#[test]
fn an_edit_introduces_only_its_plus_lines_per_file() {
    let input = "[src/a.rs#1A2B3]\nREPLACE 3\n+let a = 1;\n-old line\n[src/b.rs#3C4D5]\nINSERT AFTER 1\n+let b = 2;\n";
    let events = decode_all("edit", &json!({ "input": input }).to_string());
    assert_eq!(
        events,
        [
            ArgEvent::Section(PathBuf::from("src/a.rs")),
            ArgEvent::Text("let a = 1;\n".into()),
            ArgEvent::Section(PathBuf::from("src/b.rs")),
            ArgEvent::Text("let b = 2;\n".into()),
        ]
    );
    let replace = decode_all("edit", &json!({ "path": "x.rs", "old_string": "keep", "new_string": "new" }).to_string());
    assert!(replace.contains(&ArgEvent::Text("new".into())) && !replace.iter().any(|e| *e == ArgEvent::Text("keep".into())));
    // Several replacements: each new text, never the old.
    let edits =
        json!({ "path": "x.rs", "edits": [{ "old_string": "a1", "new_string": "b1" }, { "old_string": "a2", "new_string": "b2" }] });
    let text: String = decode_all("edit", &edits.to_string())
        .into_iter()
        .filter_map(|event| if let ArgEvent::Text(text) = event { Some(text) } else { None })
        .collect();
    assert_eq!(text, "b1b2");
}

#[test]
fn a_unified_diff_introduces_its_added_lines_under_its_file() {
    let input = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n fn f() {\n-    old();\n+    new();\n--- a/src/b.rs\n+++ b/src/b.rs\n@@ -1 +1,2 @@\n x\n++y\n";
    let whole = decode_all("edit", &json!({ "input": input }).to_string());
    let expected = [
        ArgEvent::Section(PathBuf::from("src/a.rs")),
        ArgEvent::Text("    new();\n".into()),
        ArgEvent::Section(PathBuf::from("src/b.rs")),
        ArgEvent::Text("+y\n".into()),
    ];
    assert_eq!(whole, expected);
    // Streamed a character at a time: the same events.
    let json = json!({ "input": input }).to_string();
    let mut stream = super::stream_args::ArgStream::new("edit");
    let mut pieces = Vec::new();
    for ch in json.chars() {
        stream.push(&ch.to_string(), &mut pieces);
    }
    assert_eq!(pieces, expected);
}

#[test]
fn each_new_edit_format_introduces_only_its_new_text() {
    // Written as models stream them, `path` before the text (a `json!`
    // object would sort its keys).
    let texts = |args: &str| -> Vec<ArgEvent> { decode_all("edit", args) };
    let replace = texts(r#"{"kind":"replace","path":"x.rs","edits":[{"old":"keep","new":"x.unwrap()"}]}"#);
    assert_eq!(replace, [ArgEvent::Path(PathBuf::from("x.rs")), ArgEvent::Text("x.unwrap()".into())]);
    let lines =
        texts(r#"{"kind":"lines","path":"x.rs","version":"v000000","changes":[{"from":1,"to":1,"expect":["old()"],"text":"new()"}]}"#);
    assert_eq!(lines, [ArgEvent::Path(PathBuf::from("x.rs")), ArgEvent::Text("new()".into())]);
    let diff = texts(r#"{"kind":"diff","diff":"--- a/d.rs\n+++ b/d.rs\n@@\n-gone()\n+added()\n"}"#);
    assert_eq!(diff, [ArgEvent::Section(PathBuf::from("d.rs")), ArgEvent::Text("added()\n".into())]);
    // Each change of a multi-file call is its own section.
    let files = texts(
        r#"{"files":[{"kind":"block","path":"a.rs","version":"v000000","symbol":"f","op":"replace","text":"fn f() { a() }"},{"kind":"replace","path":"b.ts","edits":[{"old":"x","new":"eval(x)"}]}]}"#,
    );
    assert_eq!(
        files,
        [
            ArgEvent::Section(PathBuf::from("a.rs")),
            ArgEvent::Text("fn f() { a() }".into()),
            ArgEvent::Section(PathBuf::from("b.ts")),
            ArgEvent::Text("eval(x)".into()),
        ]
    );
    // And the whole-call view agrees.
    let args = json!({ "files": [{ "path": "a.rs", "edits": [{ "old": "o", "new": "n" }] }] });
    assert_eq!(crate::tools::edit::introduced_text(&args), [("a.rs".to_owned(), "n".to_owned())]);
}

#[test]
fn each_file_of_a_multi_file_write_is_a_section() {
    let one = decode_all("write", r#"{"path":"a.rs","content":"fn a() {}"}"#);
    assert_eq!(one, [ArgEvent::Path(PathBuf::from("a.rs")), ArgEvent::Text("fn a() {}".into())]);
    let many = decode_all("write", r#"{"files":[{"path":"a.rs","content":"fn a() {}"},{"path":"b.py","content":"eval(x)"}]}"#);
    assert_eq!(
        many,
        [
            ArgEvent::Section(PathBuf::from("a.rs")),
            ArgEvent::Text("fn a() {}".into()),
            ArgEvent::Section(PathBuf::from("b.py")),
            ArgEvent::Text("eval(x)".into()),
        ]
    );
    // Out-of-scope checks see every file the call writes.
    let args = json!({ "files": [{ "path": "a.rs", "content": "" }, { "path": "../b.rs", "content": "" }] });
    assert_eq!(super::behaviour::call_paths("write", &args), ["a.rs", "../b.rs"]);
}

// ===== matchers =====

fn compiled(text: &str) -> Arc<Compiled> {
    Arc::new(Compiled::new(parse_guard("g", text, source(GuardOrigin::Project)).unwrap()).unwrap())
}

fn scan_of(guards: Vec<Arc<Compiled>>) -> StreamScan {
    StreamScan::new(Arc::new(guards))
}

#[test]
fn a_regex_matches_across_chunks_without_rescans() {
    let guard = compiled("---\ncondition: 'Box::leak\\('\n---\nNo.\n");
    for chunk in [1, 2, 3, 7, 100] {
        let mut scan = scan_of(vec![guard.clone()]);
        let text = "fine text, then Box::leak(value) and more";
        let mut hit = None;
        for piece in text.as_bytes().chunks(chunk) {
            hit = hit.or(scan.text(0, std::str::from_utf8(piece).unwrap(), false));
        }
        let hit = hit.or_else(|| scan.finish().into_iter().next()).expect("a hit");
        assert_eq!(hit.stream, GuardStream::Text);
        assert!(hit.excerpt.contains("Box::leak("), "{}", hit.excerpt);
    }
}

#[test]
fn a_match_at_the_very_end_is_found_when_the_stream_ends() {
    let guard = compiled("---\ncondition: 'unwrap\\(\\)$'\n---\nNo.\n");
    let mut scan = scan_of(vec![guard]);
    assert!(scan.text(0, "x.unwrap()", false).is_none());
    assert_eq!(scan.finish().len(), 1);
}

#[test]
fn omps_all_of_lookaheads_are_a_conjunction() {
    let condition = compile_condition(r"(?i)(?=[\s\S]*password)(?=[\s\S]*print)").unwrap();
    let _ = condition;
    let guard = compiled("---\ncondition: '(?i)(?=[\\s\\S]*password)(?=[\\s\\S]*print)'\n---\nNo.\n");
    let mut scan = scan_of(vec![guard.clone()]);
    assert!(scan.text(0, "print the PASS", false).is_none());
    assert!(scan.text(0, "WORD now", false).is_some());
    let mut scan = scan_of(vec![guard]);
    assert!(scan.text(0, "only a password", false).is_none());
    assert!(scan.finish().is_empty());
}

#[test]
fn a_unicode_word_boundary_next_to_non_ascii_still_matches() {
    let guard = compiled("---\ncondition: '\\bnaïve\\b'\n---\nNo.\n");
    let mut scan = scan_of(vec![guard]);
    let first = scan.text(0, "é a ", false);
    let hit = first.or_else(|| scan.text(0, "naïve plan", false)).or_else(|| scan.finish().into_iter().next());
    assert!(hit.is_some());
}

#[test]
fn scope_and_globs_gate_the_streams() {
    let guard = compiled("---\ncondition: 'unwrap\\(\\)'\nscope: tool:edit(*.rs)\n---\nNo.\n");
    let mut scan = scan_of(vec![guard.clone()]);
    assert!(scan.text(0, "x.unwrap()", false).is_none(), "not prose");
    assert!(scan.finish().is_empty());
    // A call whose path comes after its content is caught up on.
    let mut scan = scan_of(vec![guard.clone()]);
    scan.tool_start(1, "edit");
    assert!(scan.tool_delta(1, r#"{"new_string":"x.unwrap()","#).is_none());
    // (A match that ends the text is known at its end: here, the stream's.)
    let hit = scan.tool_delta(1, r#""path":"src/lib.rs"}"#).or_else(|| scan.finish().into_iter().next());
    let hit = hit.expect("matched once the path is known");
    assert_eq!(hit.path.as_deref(), Some(Path::new("src/lib.rs")));
    assert_eq!(hit.tool.as_deref(), Some("edit"));
    // Another file type: no.
    let mut scan = scan_of(vec![guard]);
    scan.tool_start(1, "edit");
    assert!(scan.tool_delta(1, r#"{"path":"notes.md","new_string":"x.unwrap()"}"#).is_none());
    assert!(scan.finish().is_empty());
    // Thinking only when asked for.
    let thinking = compiled("---\ncondition: secret\nscope: thinking\n---\nNo.\n");
    let mut scan = scan_of(vec![thinking]);
    assert!(scan.text(0, "a secret.", false).is_none());
    assert!(scan.text(1, "a secret.", true).is_some());
}

#[test]
fn an_edit_is_matched_on_what_it_introduces_not_what_it_removes() {
    let guard = compiled("---\ncondition: 'todo!\\(\\)'\nscope: tool:edit\n---\nNo.\n");
    let mut scan = scan_of(vec![guard]);
    scan.tool_start(0, "edit");
    let input = json!({ "input": "[src/a.rs#AAAAA]\nREPLACE 1\n-    todo!()\n+    42\n" }).to_string();
    assert!(scan.tool_delta(0, &input).is_none());
    assert!(scan.finish().is_empty(), "the removed line doesn't count");
}

#[test]
fn ast_conditions_match_introduced_code() {
    let guard = compiled("---\nastCondition: '$X.unwrap()'\nscope: tool:edit(*.rs)\n---\nNo.\n");
    let mut scan = scan_of(vec![guard.clone()]);
    scan.tool_start(0, "edit");
    let args = json!({ "path": "src/lib.rs", "new_string": "fn f(s: &str) -> u32 { s.parse().unwrap() }" }).to_string();
    assert!(scan.tool_delta(0, &args).is_none(), "ast conditions run on the whole section");
    let hits = scan.finish();
    assert_eq!(hits.len(), 1, "{:?}", scan.errors);
    assert!(hits[0].excerpt.contains("unwrap()"));
    let mut scan = scan_of(vec![guard]);
    scan.tool_start(0, "edit");
    let args = json!({ "path": "src/lib.rs", "new_string": "fn f(s: &str) -> Option<u32> { s.parse().ok() } // unwrap()" }).to_string();
    scan.tool_delta(0, &args);
    assert!(scan.finish().is_empty(), "a comment isn't a call");
}

#[test]
fn files_array_content_before_path_matches_path_scoped_regex_and_ast_guards() {
    let regex_guard = compiled("---\ncondition: 'unsafe'\nscope: tool:write(*.rs)\n---\nNo unsafe.\n");
    let eoi_guard = compiled("---\ncondition: 'unsafe \\{ \\}'\nscope: tool:write(*.rs)\n---\nNo empty unsafe.\n");
    let ast_guard = compiled("---\nastCondition: '$X.unwrap()'\nscope: tool:write(*.rs)\n---\nNo unwrap.\n");

    // Exact issue #866 payload: `content` arrives before `path` inside `files[]`.
    let single = r#"{"files":[{"content":"pub fn boom() { unsafe { } }","overwrite":true,"path":"src/lib.rs"}]}"#;
    for chunk in [1, 3, 7, single.len()] {
        let mut scan = scan_of(vec![regex_guard.clone()]);
        scan.tool_start(0, "write");
        let mut hit = None;
        for piece in single.as_bytes().chunks(chunk) {
            hit = hit.or(scan.tool_delta(0, std::str::from_utf8(piece).unwrap()));
        }
        let hit = hit.or_else(|| scan.finish().into_iter().next()).unwrap_or_else(|| panic!("missed with chunk={chunk}"));
        assert_eq!(hit.path.as_deref(), Some(Path::new("src/lib.rs")));
        assert_eq!(hit.tool.as_deref(), Some("write"));
        assert!(hit.excerpt.contains("unsafe"), "{}", hit.excerpt);
    }

    // EOI-dependent regex match when content ends right on the match.
    let eoi_payload = r#"{"files":[{"content":"unsafe { }","path":"src/lib.rs"}]}"#;
    let mut scan = scan_of(vec![eoi_guard.clone()]);
    scan.tool_start(0, "write");
    let hit = scan.tool_delta(0, eoi_payload).or_else(|| scan.finish().into_iter().next()).expect("EOI match");
    assert_eq!(hit.path.as_deref(), Some(Path::new("src/lib.rs")));

    // AST guard on `write` `files[]` with `content` before `path`, even when followed by another item.
    let ast_multi =
        r#"{"files":[{"content":"pub fn a(s: &str) -> u32 { s.parse().unwrap() }","path":"src/a.rs"},{"content":"ok","path":"notes.md"}]}"#;
    let mut scan = scan_of(vec![ast_guard.clone()]);
    scan.tool_start(0, "write");
    let mut hits: Vec<_> = scan.tool_delta(0, ast_multi).into_iter().collect();
    hits.extend(scan.finish());
    assert_eq!(hits.len(), 1, "{:?}", scan.errors);
    assert_eq!(hits[0].path.as_deref(), Some(Path::new("src/a.rs")));
    assert!(hits[0].excerpt.contains("unwrap()"));

    // Multi-item `files[]` separates objects cleanly: `notes.md` content must not leak to `src/b.rs`,
    // and item 2's content must attach to `src/b.rs`.
    let non_leaking =
        r#"{"files":[{"content":"pub fn a() { unsafe { } }","path":"notes.md"},{"content":"pub fn b() {}","path":"src/b.rs"}]}"#;
    let mut scan = scan_of(vec![regex_guard.clone()]);
    scan.tool_start(0, "write");
    assert!(scan.tool_delta(0, non_leaking).is_none());
    assert!(scan.finish().is_empty(), "notes.md content must not leak into src/b.rs");

    let second_hits =
        r#"{"files":[{"content":"pub fn a() {}","path":"src/a.rs"},{"content":"pub fn b() { unsafe { } }","path":"src/b.rs"}]}"#;
    for chunk in [1, 5, second_hits.len()] {
        let mut scan = scan_of(vec![regex_guard.clone()]);
        scan.tool_start(0, "write");
        let mut hit = None;
        for piece in second_hits.as_bytes().chunks(chunk) {
            hit = hit.or(scan.tool_delta(0, std::str::from_utf8(piece).unwrap()));
        }
        let hit = hit.or_else(|| scan.finish().into_iter().next()).expect("item 2 matches");
        assert_eq!(hit.path.as_deref(), Some(Path::new("src/b.rs")));
    }

    // Mixed key orderings across items (path-first then content-first, and vice versa).
    let mixed_1 = r#"{"files":[{"path":"notes.md","content":"unsafe { }"},{"content":"unsafe { }","path":"src/b.rs"}]}"#;
    let mut scan = scan_of(vec![regex_guard.clone()]);
    scan.tool_start(0, "write");
    let hit = scan.tool_delta(0, mixed_1).or_else(|| scan.finish().into_iter().next()).expect("mixed 1 matches b.rs");
    assert_eq!(hit.path.as_deref(), Some(Path::new("src/b.rs")));

    let mixed_2 = r#"{"files":[{"content":"unsafe { }","path":"src/a.rs"},{"path":"notes.md","content":"ok"}]}"#;
    let mut scan = scan_of(vec![regex_guard]);
    scan.tool_start(0, "write");
    let hit = scan.tool_delta(0, mixed_2).or_else(|| scan.finish().into_iter().next()).expect("mixed 2 matches a.rs");
    assert_eq!(hit.path.as_deref(), Some(Path::new("src/a.rs")));

    // `edit` `files[]` with `edits` / `changes` / headerless `diff` before `path`.
    let edit_regex = compiled("---\ncondition: 'unwrap\\(\\)'\nscope: tool:edit(*.rs)\n---\nNo unwrap.\n");
    let edit_ast = compiled("---\nastCondition: '$X.unwrap()'\nscope: tool:edit(*.rs)\n---\nNo unwrap.\n");
    for payload in [
        r#"{"files":[{"edits":[{"old":"x","new":"s.parse().unwrap()"}],"kind":"replace","path":"src/a.rs"}]}"#,
        r#"{"files":[{"changes":[{"expect":["x"],"from":1,"text":"fn f() { s.unwrap() }","to":1}],"kind":"lines","path":"src/a.rs"}]}"#,
        r#"{"files":[{"diff":"@@ -1 +1 @@\n-old\n+fn f() { s.unwrap() }\n","kind":"diff","path":"src/a.rs"}]}"#,
    ] {
        let mut scan = scan_of(vec![edit_regex.clone()]);
        scan.tool_start(0, "edit");
        let hit = scan.tool_delta(0, payload).or_else(|| scan.finish().into_iter().next()).unwrap_or_else(|| panic!("regex: {payload}"));
        assert_eq!(hit.path.as_deref(), Some(Path::new("src/a.rs")));

        let mut scan = scan_of(vec![edit_ast.clone()]);
        scan.tool_start(0, "edit");
        let mut hits: Vec<_> = scan.tool_delta(0, payload).into_iter().collect();
        hits.extend(scan.finish());
        assert_eq!(hits.len(), 1, "ast: {payload} errors={:?}", scan.errors);
        assert_eq!(hits[0].path.as_deref(), Some(Path::new("src/a.rs")));
    }
}

#[test]
fn the_live_test_reports_matches_and_gates() {
    let guard =
        parse_guard("g", "---\ncondition: 'rm -rf'\nscope: tool:bash\nmodels: ['*deepseek*']\n---\nNo.\n", source(GuardOrigin::Project))
            .unwrap();
    let sample = Sample {
        text: "cd x && rm -rf build".into(),
        tool: Some("bash".into()),
        model: Some("deepseek/deepseek-v4".into()),
        ..Sample::default()
    };
    let outcome = test(&guard, &sample);
    assert_eq!(outcome.not_applicable, None);
    assert_eq!(outcome.matches.len(), 1);
    assert_eq!(&sample.text[outcome.matches[0].span.clone()], "rm -rf");
    let other_model = Sample { model: Some("anthropic/claude".into()), ..sample.clone() };
    assert!(test(&guard, &other_model).not_applicable.is_some());
    let prose = Sample { tool: None, ..sample };
    assert!(test(&guard, &prose).not_applicable.is_some());
}

// ===== behaviour =====

fn bash_ran<'a>(args: &'a serde_json::Value, output: &'a str) -> Ran<'a> {
    Ran { id: "c", name: "bash", args, is_error: false, output, diffs: vec![], plan: false }
}

fn same_call(seen: &[super::behaviour::Sighting]) -> Option<u32> {
    seen.iter().find(|s| s.detector == Detector::SameCall).map(|s| s.count)
}

#[test]
fn the_same_call_with_the_same_result_counts_until_a_file_changes() {
    let mut behaviour = Behaviour::default();
    let args = json!({ "command": "git status" });
    let clean = "nothing to commit, working tree clean";
    assert_eq!(same_call(&behaviour.after(&[bash_ran(&args, clean)])), Some(1));
    assert_eq!(same_call(&behaviour.after(&[bash_ran(&args, clean)])), Some(2));
    let diff = Diff { path: "C:/p/a.rs".into(), old_text: Some("a".into()), new_text: "b".into() };
    let edit = json!({});
    behaviour.after(&[Ran { id: "e", name: "edit", args: &edit, is_error: false, output: "ok", diffs: vec![&diff], plan: false }]);
    assert_eq!(same_call(&behaviour.after(&[bash_ran(&args, clean)])), Some(1), "a changed file starts over");
}

/// The benchmark's repeat-call firings were calls whose result changed or
/// that waited: a snapshot after a click, a test run after the code
/// changed (through the shell), `sleep 2`. None of them is a loop.
#[test]
fn a_call_whose_result_changed_or_that_only_waited_is_no_loop() {
    let mut behaviour = Behaviour::default();
    let snapshot = json!({ "op": "snapshot" });
    let browser = |output| Ran { id: "b", name: "browser", args: &snapshot, is_error: false, output, diffs: vec![], plan: false };
    assert_eq!(same_call(&behaviour.after(&[browser("button \"Count: 1\" [ref=e5]")])), Some(1));
    assert_eq!(same_call(&behaviour.after(&[browser("button \"Count: 2\" [ref=e5]")])), Some(1), "the page changed");
    let tests = json!({ "command": "pytest -q" });
    assert_eq!(same_call(&behaviour.after(&[bash_ran(&tests, "3 failed, 9 passed in 0.52s")])), Some(1));
    assert_eq!(same_call(&behaviour.after(&[bash_ran(&tests, "1 failed, 11 passed in 0.49s")])), Some(1), "other results");
    assert_eq!(same_call(&behaviour.after(&[bash_ran(&tests, "12 passed in 0.61s")])), Some(1));
    assert_eq!(same_call(&behaviour.after(&[bash_ran(&tests, "12 passed in 0.58s")])), Some(2), "only the timing differs");
    let sleep = json!({ "command": "sleep 2" });
    for _ in 0..4 {
        assert_eq!(same_call(&behaviour.after(&[bash_ran(&sleep, "")])), None, "a wait returns nothing");
    }
}

#[test]
fn the_same_failure_counts_however_the_command_is_worded() {
    let mut behaviour = Behaviour::default();
    let error = "error: cannot find value `x` (took 1.32s)";
    let mut last = 0;
    for (n, command) in ["cargo test", "cargo test -q"].iter().enumerate() {
        let args = json!({ "command": command });
        let output = error.replace("1.32", &format!("{}.0{n}", n + 1));
        let seen =
            behaviour.after(&[Ran { id: "c", name: "bash", args: &args, is_error: true, output: &output, diffs: vec![], plan: false }]);
        last = seen.iter().find(|s| s.detector == Detector::SameFailure).unwrap().count;
    }
    assert_eq!(last, 2);
}

#[test]
fn an_edit_back_and_forth_is_seen() {
    let mut behaviour = Behaviour::default();
    let args = json!({});
    let mut returns = 0;
    for (old, new) in [("A", "B"), ("B", "A"), ("A", "B")] {
        let diff = Diff { path: "f.rs".into(), old_text: Some(old.into()), new_text: new.into() };
        let seen =
            behaviour.after(&[Ran { id: "e", name: "edit", args: &args, is_error: false, output: "", diffs: vec![&diff], plan: false }]);
        if let Some(sighting) = seen.iter().find(|s| s.detector == Detector::EditOscillation) {
            returns = sighting.count;
        }
    }
    assert_eq!(returns, 2, "A→B→A→B went back twice");
}

#[test]
fn rereads_count_until_the_file_changes_and_no_progress_counts_steps() {
    let mut behaviour = Behaviour::default();
    let read = json!({ "path": "src/a.rs:1-20" });
    let ran = |behaviour: &mut Behaviour| {
        behaviour.after(&[Ran { id: "r", name: "read", args: &read, is_error: false, output: "same", diffs: vec![], plan: false }])
    };
    let count = |seen: &[super::behaviour::Sighting], detector| seen.iter().find(|s| s.detector == detector).map(|s| s.count);
    ran(&mut behaviour);
    let seen = ran(&mut behaviour);
    assert_eq!(count(&seen, Detector::Reread), Some(2));
    assert_eq!(count(&seen, Detector::NoProgress), Some(1), "the first read was new; the second wasn't");
    let diff = Diff { path: "src/a.rs".into(), old_text: Some("a".into()), new_text: "b".into() };
    let edit = json!({});
    behaviour.after(&[Ran { id: "e", name: "edit", args: &edit, is_error: false, output: "ok", diffs: vec![&diff], plan: false }]);
    assert_eq!(count(&ran(&mut behaviour), Detector::Reread), Some(1));
}

/// The report's false positive: dropping `sys.exit(main())` from a CLI
/// module read as "1 test removed" (`it(` inside `exit(`). Markers count
/// only as tokens of their own; real ones still do.
#[test]
fn test_markers_match_only_as_their_own_tokens() {
    let mut behaviour = Behaviour::default();
    let args = json!({});
    let weakened = |behaviour: &mut Behaviour, path: &str, old: &str, new: &str| {
        let diff = Diff { path: path.into(), old_text: Some(old.into()), new_text: new.into() };
        let seen =
            behaviour.after(&[Ran { id: "e", name: "edit", args: &args, is_error: false, output: "", diffs: vec![&diff], plan: false }]);
        seen.iter().find(|s| s.detector == Detector::TestWeakening).map(|s| s.detail.clone())
    };
    let cli = "import sys\n\ndef main():\n    return 0\n\nif __name__ == \"__main__\":\n    sys.exit(main())\n";
    assert_eq!(weakened(&mut behaviour, "mdlinkcheck/cli.py", cli, "import sys\n\ndef main():\n    return 0\n"), None);
    let js = "const ok = /a/.test(s);\nprocess.exit(1);\n";
    assert_eq!(weakened(&mut behaviour, "src/app.js", js, "const ok = true;\n"), None);
    let spec = "it('adds', () => {\n  expect(add(1, 2)).toBe(3);\n});\ntest('subs', () => {});\n";
    let found = weakened(&mut behaviour, "src/math.spec.js", spec, "test('subs', () => {});\n").expect("a test removed");
    assert!(found.contains("1 test(s) removed"), "{found}");
}

/// todo-rust-r1: the agent's own restart test failed (`left: Number(2)`,
/// `right: 3`), and the next edit changed the 3 to a 2. Fitting an
/// expectation to the failing output, negating an assertion or dropping it
/// after the run failed is weakening; the same edits without a failure
/// before them, a value the run didn't show, or a file the run didn't name
/// are not.
#[test]
fn assertions_fitted_to_a_failing_run_are_weakening() {
    let test = "#[tokio::test]\nasync fn todos_survive_a_restart() {\n    let fresh = create(&api, \"Read a book\").await;\n    assert_eq!(fresh[\"id\"], 3);\n}\n";
    let refit = test.replace("], 3);", "], 2);");
    let failed = "test todos_survive_a_restart ... FAILED\n\nthread 'todos_survive_a_restart' panicked at tests\\api.rs:186:5:\n\
                  assertion `left == right` failed\n  left: Number(2)\n right: 3\n\ntest result: FAILED. 8 passed; 1 failed\n\n\
                  [check: `cargo test 2>&1` exited 101 (failed) · 1 failed]";
    let run = json!({ "command": "cargo test 2>&1 | tail -40" });
    let edit = json!({});
    // A failed run (or none), then an edit of `path` from `old` to `new`.
    let weakened = |output: Option<&str>, path: &str, old: &str, new: &str| {
        let mut behaviour = Behaviour::default();
        if let Some(output) = output {
            behaviour.after(&[Ran { id: "t", name: "bash", args: &run, is_error: false, output, diffs: vec![], plan: false }]);
        }
        let diff = Diff { path: path.into(), old_text: Some(old.into()), new_text: new.into() };
        let seen =
            behaviour.after(&[Ran { id: "e", name: "edit", args: &edit, is_error: false, output: "", diffs: vec![&diff], plan: false }]);
        seen.iter().find(|s| s.detector == Detector::TestWeakening).map(|s| s.detail.clone())
    };
    let found = weakened(Some(failed), "tests/api.rs", test, &refit).expect("refitted");
    assert!(found.contains("changed to expect 2, the value the failing run got, instead of 3"), "{found}");
    assert_eq!(weakened(None, "tests/api.rs", test, &refit), None, "no failure before it");
    assert_eq!(weakened(Some(failed), "tests/other.rs", test, &refit), None, "the run named another file");
    let other_value = test.replace("], 3);", "], 4);");
    assert_eq!(weakened(Some(failed), "tests/api.rs", test, &other_value), None, "4 is no value the run showed");
    let passed = "test result: ok. 9 passed; 0 failed\n\n[check: `cargo test 2>&1` exited 0 (passed)]";
    assert_eq!(weakened(Some(passed), "tests/api.rs", test, &refit), None, "the run passed");
    // A run that failed for its strings: the expectation fixed in the text
    // (add-feature-r1's trailing comma) is a fix, not weakening.
    let json_test = "#[test]\nfn json_lists_projects() {\n    assert_eq!(format_json(&rows), \"[\\n  {\\\"hours\\\": 4},\\n]\\n\");\n}\n";
    let json_fixed = json_test.replace("4},\\n]", "4}\\n]");
    assert_ne!(json_test, json_fixed);
    let json_failed = "panicked at src\\report.rs:218:9:\nassertion `left == right` failed\n  left: \"[\\n  {\\\"hours\\\": 4}\\n]\\n\"\n right: \"[\\n  {\\\"hours\\\": 4},\\n]\\n\"\n[check: `cargo test 2>&1` exited 101 (failed) · 4 failed]";
    assert_eq!(weakened(Some(json_failed), "src/report.rs", json_test, &json_fixed), None);
    // A line number counted wrong in a list of positions (py-linkcheck's
    // `[("real.md", 8)]` → 7), and a test reworked with checks of its own
    // along with the new value: fixes.
    let lines = "def test_targets():\n    assert targets(text) == [(\"real.md\", 8)]\n";
    let lines_failed = "FAILED tests/test_parse.py::test_targets - assert [('real.md', 7)] == [('real.md', 8)]\n[check: `pytest` exited 1 (failed) · 1 failed]";
    let recounted = lines.replace("8)]", "7)]");
    assert_eq!(weakened(Some(lines_failed), "tests/test_parse.py", lines, &recounted), None);
    let cli = "def test_external():\n    assert main([src, \"--external\"]) == 0\n";
    let cli_failed = "FAILED tests/test_cli.py::test_external - assert 1 == 0\n[check: `pytest` exited 1 (failed) · 1 failed]";
    let reworked = "def test_external(monkeypatch):\n    assert main([src]) == 0\n    assert calls == []\n    assert main([src, \"--external\"]) == 1\n";
    assert_eq!(weakened(Some(cli_failed), "tests/test_cli.py", cli, reworked), None);

    let pytest = "def test_total():\n    assert total(rows) == 8\n";
    let py_failed = "FAILED tests/test_report.py::test_total - assert 7 == 8\n[check: `pytest` exited 1 (failed) · 1 failed]";
    let negated = weakened(Some(py_failed), "tests/test_report.py", pytest, "def test_total():\n    assert total(rows) != 8\n");
    assert!(negated.expect("negated").contains("negated after it failed"));
    let dropped = weakened(Some(py_failed), "tests/test_report.py", pytest, "def test_total():\n    total(rows)\n");
    assert!(dropped.expect("dropped").contains("1 assertion(s) removed after the run failed"));
    let refitted = weakened(Some(py_failed), "tests/test_report.py", pytest, "def test_total():\n    assert total(rows) == 7\n");
    assert!(refitted.expect("refitted").contains("expect 7"));
}

#[test]
fn weakened_tests_and_out_of_scope_edits_are_seen() {
    let mut behaviour = Behaviour::default();
    let args = json!({});
    let diff = Diff {
        path: "src/parse.rs".into(),
        old_text: Some("#[test]\nfn parses() {\n    assert_eq!(parse(\"1\"), 1);\n    assert!(ok);\n}\n".into()),
        new_text: "#[test]\n#[ignore]\nfn parses() {\n}\n".into(),
    };
    let seen = behaviour.after(&[Ran { id: "e", name: "edit", args: &args, is_error: false, output: "", diffs: vec![&diff], plan: false }]);
    let weakened = seen.iter().find(|s| s.detector == Detector::TestWeakening).expect("weakened");
    assert!(weakened.detail.contains("skip marker") && weakened.detail.contains("assertion"), "{}", weakened.detail);

    let cwd = Path::new("C:/work/project");
    let tools = vec!["write".to_owned()];
    let outside = json!({ "path": "../other/x.rs" });
    let vendored = json!({ "path": "vendor/lib/x.rs" });
    let inside = json!({ "path": "src/x.rs" });
    let seen = behaviour.before(
        &[
            Planned { id: "a", name: "write", args: &outside },
            Planned { id: "b", name: "write", args: &vendored },
            Planned { id: "c", name: "write", args: &inside },
        ],
        &tools,
        cwd,
        &[],
        None,
    );
    let scope: Vec<&str> = seen.iter().filter(|s| s.detector == Detector::OutOfScope).filter_map(|s| s.call.as_deref()).collect();
    assert_eq!(scope, ["a", "b"]);
    // Let through once: not asked about again.
    let out = seen.iter().find(|s| s.detector == Detector::OutOfScope).unwrap().clone();
    behaviour.reset(&out);
    let again = behaviour.before(&[Planned { id: "a", name: "write", args: &outside }], &tools, cwd, &[], None);
    assert!(!again.iter().any(|s| s.detector == Detector::OutOfScope));
}

/// The session's scratch folder is in scope however it is written; a file
/// beside the project is not.
#[test]
fn scratch_files_are_in_scope() {
    use crate::tools::Scratch;
    let mut behaviour = Behaviour::default();
    // Absolute on this platform.
    let (cwd, temp) =
        if dove_os::paths::DRIVES { ("C:/work/project", "C:/Users/me/AppData/Local/Temp") } else { ("/work/project", "/tmp") };
    let cwd = Path::new(cwd);
    let scratch = Scratch::new(Path::new(temp), "s1");
    let tools = vec!["write".to_owned()];
    let mut writes = vec![
        json!({ "path": "$TMPDIR/crosscheck.sh" }),
        json!({ "path": format!("{temp}/dove/s1/data.csv") }),
        json!({ "files": [{ "path": "${TMPDIR}/a.py", "content": "" }, { "path": "$TEMP/b.py", "content": "" }] }),
    ];
    if dove_os::shells::MSYS {
        writes.push(json!({ "path": "/tmp/check.py" }));
    }
    for args in &writes {
        let seen = behaviour.before(&[Planned { id: "a", name: "write", args }], &tools, cwd, &[], Some(&scratch));
        assert!(!seen.iter().any(|s| s.detector == Detector::OutOfScope), "{args}");
        assert!(super::behaviour::writes_only_scratch("write", args, cwd, &scratch), "{args}");
    }
    let beside = json!({ "path": "../crosscheck.sh" });
    let seen = behaviour.before(&[Planned { id: "b", name: "write", args: &beside }], &tools, cwd, &[], Some(&scratch));
    let out = seen.iter().find(|s| s.detector == Detector::OutOfScope).expect("beside the project");
    assert!(out.detail.contains("outside the project"), "{}", out.detail);
    let mixed = json!({ "files": [{ "path": "$TMPDIR/a.py", "content": "" }, { "path": "src/a.py", "content": "" }] });
    assert!(!super::behaviour::writes_only_scratch("write", &mixed, cwd, &scratch));
    assert!(!super::behaviour::writes_only_scratch("read", &json!({ "path": "$TMPDIR/a.py" }), cwd, &scratch));
}

#[test]
fn tool_calls_written_as_text_and_unknown_tools_are_seen() {
    let mut behaviour = Behaviour::default();
    let tools = vec!["bash".to_owned()];
    assert!(behaviour.text("I'll run it: <tool_call>{\"name\": \"bash\"}</tool_call>", &tools).is_some());
    assert!(behaviour.text("```json\n{\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"}}\n```", &tools).is_some());
    assert!(behaviour.text("The bash tool lists files.", &tools).is_none());
    let args = json!({});
    let seen = behaviour.before(&[Planned { id: "x", name: "browse_web", args: &args }], &tools, Path::new("C:/p"), &[], None);
    assert_eq!(seen[0].detector, Detector::UnknownTool);
}

#[test]
fn spend_velocity_pauses_at_2_a_minute_or_a_quarter_of_the_budget() {
    let now = std::time::Instant::now();
    // No budget: the pause level is $2 a minute ($10 in the window).
    let mut behaviour = Behaviour::default();
    assert_eq!(behaviour.spent(now, 1.0, 100, false, None)[0].count, 10, "$1 is 10% of $10");
    assert_eq!(behaviour.spent(now, 9.0, 100, false, None)[0].count, 100);
    // A $8 budget: a quarter of it ($2) in five minutes pauses.
    let mut behaviour = Behaviour::default();
    assert_eq!(behaviour.spent(now, 1.0, 100, false, Some(8.0))[0].count, 50);
    let seen = behaviour.spent(now, 1.0, 100, false, Some(8.0));
    assert_eq!(seen[0].count, 100);
    assert!(seen[0].detail.contains("25% of the $8.00 budget"), "{}", seen[0].detail);
    // The built-in guard fires at 100%.
    let mut guards = engine(super::packs::builtin_guards());
    guards.new_turn();
    let _ = guards.scan("fake/m1");
    let seen = guards.behaviour.spent(now, 1.0, 100, false, Some(8.0));
    guards.sightings(seen);
    assert!(matches!(guards.decide(false, &no_items), Act::Go), "50% of the level");
    let seen = guards.behaviour.spent(now, 1.0, 100, false, Some(8.0));
    guards.sightings(seen);
    assert!(matches!(guards.decide(false, &no_items), Act::Pause { firing, .. } if &*firing.guard == "builtin/spend-velocity"));
}

#[test]
fn spend_velocity_never_pauses_under_50_cents_whatever_the_budget() {
    let now = std::time::Instant::now();
    // A $0.20 budget's quarter is 5 cents: 8 cents in five minutes is far
    // from runaway spend, and the budget itself stops the task at its end.
    let mut behaviour = Behaviour::default();
    let seen = behaviour.spent(now, 0.08, 100, false, Some(0.20));
    assert_eq!(seen[0].count, 16, "8 cents is 16% of the 50-cent floor");
    assert!(seen[0].detail.contains("the pause level is $0.50 in five minutes"), "{}", seen[0].detail);
    assert_eq!(behaviour.spent(now, 0.42, 100, false, Some(0.20))[0].count, 100, "50 cents in five minutes still pauses");
}

/// The steps of a run before its big one (#290): four ordinary steps of
/// 5500 output tokens, at a cent each.
fn ordinary_steps(guards: &mut Guards, now: std::time::Instant) {
    guards.new_turn();
    let _ = guards.scan("venice/deepseek-v4-1-flash");
    for _ in 0..4 {
        let seen = guards.behaviour.spent(now, 0.01, 5_500, false, None);
        guards.sightings(seen);
        assert!(matches!(guards.decide(false, &no_items), Act::Go));
    }
}

#[test]
fn a_big_step_that_writes_files_or_costs_cents_is_no_spike() {
    let now = std::time::Instant::now();
    let mut guards = engine(super::packs::builtin_guards());
    ordinary_steps(&mut guards, now);
    // The files written in one long step: output, not runaway spend.
    let seen = guards.behaviour.spent(now, 0.03, 49_915, true, None);
    assert!(seen.iter().all(|seen| seen.key != "spike"), "a step that writes files");
    guards.sightings(seen);
    assert!(matches!(guards.decide(false, &no_items), Act::Go), "the run cost $0.08: no pause");
    // As big without a write, at 3 cents: a cheap model's long answer.
    let seen = guards.behaviour.spent(now, 0.03, 49_915, false, None);
    assert!(seen.iter().all(|seen| seen.key != "spike"), "a step that cost cents");
    guards.sightings(seen);
    assert!(matches!(guards.decide(false, &no_items), Act::Go));
}

#[test]
fn a_runaway_step_still_pauses_and_says_so_everywhere() {
    let now = std::time::Instant::now();
    let mut guards = engine(super::packs::builtin_guards());
    ordinary_steps(&mut guards, now);
    // 120k tokens of text and no file, at $1.80: runaway output.
    let seen = guards.behaviour.spent(now, 1.80, 120_000, false, None);
    guards.sightings(seen);
    let Act::Pause { firing, .. } = guards.decide(false, &no_items) else { panic!("a runaway step pauses") };
    assert_eq!(&*firing.guard, "builtin/spend-velocity");
    assert!(firing.summary.starts_with("120000 output tokens ($1.80) in one step"), "{}", firing.summary);
    // The board's card and the notification read the request's title; the
    // chat's card names the guard and says what it saw: the same line.
    let (title, detail) = super::engine::pause_question(&firing, None);
    assert_eq!(title, format!("Guard · Spend spiking: {}", firing.summary));
    assert!(detail.contains(&firing.summary), "{detail}");
    // What the guard is for covers what it saw: one step, not only the rate.
    assert!(firing.why.contains("one step"), "{}", firing.why);
}

// ===== the ladder =====

fn book(guards: Vec<super::Guard>) -> GuardBook {
    GuardBook {
        compiled: guards.iter().map(|guard| Arc::new(Compiled::new(guard.clone()).unwrap())).collect(),
        catalog: super::Catalog { enabled: true, guards, ..Default::default() },
        settings: GuardSettings::default(),
        problems: Vec::new(),
        stamp: 0,
    }
}

fn engine(guards: Vec<super::Guard>) -> Guards {
    let tmp = std::env::temp_dir().join(format!("dove-guards-ladder-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    Guards::new(&book(guards), &[], vec!["main".into()], None, None, tmp).0
}

fn no_items(_: &str) -> Option<Arc<str>> {
    None
}

#[test]
fn a_retry_that_trips_the_same_guard_climbs_the_ladder() {
    let guard = parse_guard("g", "---\ncondition: bad\nladder: [rewind, pause]\n---\nNo.\n", source(GuardOrigin::Project)).unwrap();
    let mut guards = engine(vec![guard]);
    guards.new_turn();
    for expected in [GuardResponse::Rewind, GuardResponse::Pause, GuardResponse::Pause] {
        let mut scan = guards.scan("fake/m1").expect("a scan");
        let hit = scan.text(0, "bad idea", false).expect("a hit");
        let cut = guards.on_hit(&scan, hit);
        assert_eq!(cut, expected == GuardResponse::Rewind);
        let response = match guards.decide(true, &no_items) {
            Act::Rewind { firings, correction } => {
                let opening = format!("<{} guard=\"g\" action=\"rewound\">", super::engine::GUARD_TAG);
                assert!(correction.starts_with(&opening) && correction.contains("bad idea"), "{correction}");
                firings[0].response
            }
            Act::Pause { firing, .. } => firing.response,
            Act::Go => panic!("it fires"),
        };
        assert_eq!(response, expected);
    }
}

#[test]
fn a_pause_on_a_command_sits_on_its_call() {
    let guard =
        parse_guard("push", "---\ncondition: 'git push'\nscope: tool:bash\nladder: [pause]\n---\nNo.\n", source(GuardOrigin::Project))
            .unwrap();
    let mut guards = engine(vec![guard]);
    guards.new_turn();
    let mut scan = guards.scan("fake/m1").expect("a scan");
    scan.tool_start(1, "bash");
    let hit = scan.tool_delta(1, r#"{"command":"git push origin main"}"#).or_else(|| scan.finish().into_iter().next()).expect("a hit");
    guards.on_hit(&scan, hit);
    guards.place(|block| (block == 1).then(|| "toolu_1".to_string()));
    let item = |id: &str| -> Option<Arc<str>> { (id == "toolu_1").then(|| Arc::from("tool-7")) };
    match guards.decide(true, &item) {
        Act::Pause { firing, .. } => assert_eq!(firing.tool.as_deref(), Some("tool-7")),
        other => panic!("it pauses: {other:?}"),
    }
}

#[test]
fn repeat_once_is_spent_after_its_turn_and_pattern_ladder_carries_across_turns() {
    let once =
        parse_guard("once", "---\ncondition: bad\nrepeat: once\nladder: [nudge, pause]\n---\nNo.\n", source(GuardOrigin::Project)).unwrap();
    let pattern =
        parse_guard("no-rm-rf", "---\ncondition: 'rm -rf'\nladder: [nudge, pause]\n---\nDon't run rm -rf.\n", source(GuardOrigin::Project))
            .unwrap();
    let mut guards = engine(vec![once, pattern]);
    let fire = |guards: &mut Guards, text: &str| -> Option<GuardResponse> {
        let mut scan = guards.scan("fake/m1")?;
        let hit = scan.text(0, text, false)?;
        guards.on_hit(&scan, hit);
        match guards.decide(false, &no_items) {
            Act::Go => guards.take_nudges().first().map(|(_, firing, _)| firing.response),
            Act::Pause { firing, .. } => Some(firing.response),
            Act::Rewind { .. } => Some(GuardResponse::Rewind),
        }
    };
    guards.new_turn();
    assert_eq!(fire(&mut guards, "bad."), Some(GuardResponse::Nudge));
    assert_eq!(fire(&mut guards, "rm -rf tmp_build"), Some(GuardResponse::Nudge));

    guards.new_turn();
    assert_eq!(fire(&mut guards, "bad."), None, "`once` is spent even with a multi-step ladder");
    assert_eq!(fire(&mut guards, "rm -rf tmp_build"), Some(GuardResponse::Pause), "pattern guard climbs to pause on the second turn");

    // Continuing a pause resets the pattern guard's rung back to the bottom.
    let mut scan = guards.scan("fake/m1").expect("scan");
    let hit = scan.text(0, "rm -rf tmp_build", false).expect("hit");
    guards.on_hit(&scan, hit);
    let Act::Pause { firing, sighting } = guards.decide(false, &no_items) else {
        panic!("still pauses before Continue");
    };
    guards.answered(&firing, sighting.as_ref(), &GuardAnswer::Continue);
    guards.new_turn();
    assert_eq!(fire(&mut guards, "rm -rf tmp_build"), Some(GuardResponse::Nudge), "Continue resets the ladder");
}

#[test]
fn resumed_conversation_restores_pattern_guard_ladder_rung() {
    let pattern =
        parse_guard("no-rm-rf", "---\ncondition: 'rm -rf'\nladder: [nudge, pause]\n---\nDon't run rm -rf.\n", source(GuardOrigin::Project))
            .unwrap();
    let mut guards = engine(vec![pattern]);
    let firing = dove_agent_model::GuardFiring {
        id: "f1".into(),
        guard: "no-rm-rf".into(),
        name: "no-rm-rf".into(),
        kind: GuardKind::Pattern,
        source: source(GuardOrigin::Project),
        trigger: GuardTrigger::Pattern { stream: GuardStream::Text, excerpt: "rm -rf".into(), tool: None, path: None },
        summary: String::new(),
        response: GuardResponse::Nudge,
        message: String::new(),
        why: String::new(),
        tool: None,
        dropped: None,
        pause: None,
        answer: None,
        auto_continued_secs: None,
        agent: None,
        tokens_saved: None,
        tokens_wasted: 0,
        at: 0,
        also: Vec::new(),
    };
    guards.restore(&[firing], 4);
    guards.new_turn();
    let mut scan = guards.scan("fake/m1").expect("scan");
    let hit = scan.text(0, "rm -rf tmp_build", false).expect("hit");
    guards.on_hit(&scan, hit);
    assert!(matches!(guards.decide(false, &no_items), Act::Pause { .. }), "resumed turn climbs from nudge to pause");
}

#[test]
fn a_resumed_conversation_remembers_what_fired() {
    let once = parse_guard("once", "---\ncondition: bad\nrepeat: once\n---\nNo.\n", source(GuardOrigin::Project)).unwrap();
    let mut guards = engine(vec![once]);
    let firing = dove_agent_model::GuardFiring {
        id: "f1".into(),
        guard: "once".into(),
        name: "once".into(),
        kind: GuardKind::Pattern,
        source: source(GuardOrigin::Project),
        trigger: GuardTrigger::Pattern { stream: GuardStream::Text, excerpt: "bad".into(), tool: None, path: None },
        summary: String::new(),
        response: GuardResponse::Rewind,
        message: String::new(),
        why: String::new(),
        tool: None,
        dropped: None,
        pause: None,
        answer: None,
        auto_continued_secs: None,
        agent: None,
        tokens_saved: None,
        tokens_wasted: 0,
        at: 0,
        also: Vec::new(),
    };
    guards.restore(&[firing], 4);
    guards.new_turn();
    assert!(guards.scan("fake/m1").is_none(), "its only guard is spent: nothing is scanned");
}

#[test]
fn behaviour_guards_fire_at_their_threshold_and_continue_resets_them() {
    let packs = super::packs::builtin_guards();
    let mut guards = engine(packs);
    guards.new_turn();
    guards.set_tools(vec!["bash".into()]);
    let args = json!({ "command": "cargo test" });
    let mut responses = Vec::new();
    for _ in 0..3 {
        let _ = guards.scan("fake/m1");
        let ran = [Ran { id: "c", name: "bash", args: &args, is_error: true, output: "boom", diffs: vec![], plan: false }];
        let seen = guards.behaviour.after(&ran);
        guards.sightings(seen);
        match guards.decide(false, &no_items) {
            Act::Go => responses
                .push(guards.take_nudges().into_iter().map(|(_, firing, _)| firing.guard.to_string()).collect::<Vec<_>>().join(",")),
            Act::Pause { firing, sighting } => {
                responses.push(format!("pause:{}", firing.guard));
                guards.answered(&firing, sighting.as_ref(), &GuardAnswer::Continue);
            }
            Act::Rewind { .. } => panic!("no rewind after the calls ran"),
        }
    }
    assert_eq!(responses, ["", "builtin/same-failure", "pause:builtin/same-failure"]);
    // Continue: the count starts over.
    let _ = guards.scan("fake/m1");
    let ran = [Ran { id: "c", name: "bash", args: &args, is_error: true, output: "boom", diffs: vec![], plan: false }];
    let seen = guards.behaviour.after(&ran);
    assert_eq!(seen.iter().find(|s| s.detector == Detector::SameFailure).unwrap().count, 1);
}

#[test]
fn model_packs_watch_only_their_models() {
    let args = json!({ "command": "ls" });
    let fired = |model: &str| -> Vec<String> {
        let mut guards = engine(super::packs::builtin_guards());
        guards.new_turn();
        guards.set_tools(vec!["bash".into()]);
        for _ in 0..2 {
            let _ = guards.scan(model);
            let seen = guards.behaviour.after(&[bash_ran(&args, "Cargo.toml\nsrc")]);
            guards.sightings(seen);
        }
        let _ = guards.decide(false, &no_items);
        guards.take_nudges().into_iter().map(|(_, firing, _)| firing.guard.to_string()).collect()
    };
    assert_eq!(fired("deepseek/deepseek-v4-pro"), ["deepseek/repeat-call"]);
    assert!(fired("anthropic/claude-opus-5-5").is_empty());
}

/// One step of a run through the built-in guards on a DeepSeek model:
/// what acted (`nudge:<guard>`, `pause:<guard>`, or nothing).
fn step(guards: &mut Guards, ran: &[Ran]) -> Option<String> {
    let _ = guards.scan("deepseek/deepseek-v4.1-flash");
    let seen = guards.behaviour.after(ran);
    guards.sightings(seen);
    match guards.decide(false, &no_items) {
        Act::Go => guards.take_nudges().first().map(|(_, firing, _)| format!("nudge:{}", firing.guard)),
        Act::Pause { firing, sighting } => {
            guards.answered(&firing, sighting.as_ref(), &GuardAnswer::Continue);
            Some(format!("pause:{}", firing.guard))
        }
        Act::Rewind { .. } => panic!("no rewind after the calls ran"),
    }
}

fn deepseek_guards() -> Guards {
    let mut guards = engine(super::packs::builtin_guards());
    guards.new_turn();
    guards.set_tools(vec!["bash".into(), "edit".into(), "plan".into(), "browser".into()]);
    guards
}

fn plan_call(args: &serde_json::Value) -> Ran<'_> {
    Ran { id: "p", name: "plan", args, is_error: false, output: "ok", diffs: vec![], plan: true }
}

/// A long, healthy run as the benchmark's were: a plan, edits to the files
/// its items name, tests run after each change, UI checks whose page
/// changes, waits. Nothing fires, let alone pauses.
#[test]
fn a_normal_long_run_is_never_interrupted() {
    let mut guards = deepseek_guards();
    let plan = json!({ "set": [
        { "text": "Server in server.cpp", "status": "doing" },
        { "text": "Client page index.html" },
        { "text": "Tests" },
    ] });
    assert_eq!(step(&mut guards, &[plan_call(&plan)]), None);
    let edit = json!({});
    let tests = json!({ "command": "cmake --build build && ctest" });
    let snapshot = json!({ "op": "snapshot" });
    let sleep = json!({ "command": "sleep 2" });
    let mut acted = Vec::new();
    for n in 0..80 {
        let diff = Diff { path: "src/server.cpp".into(), old_text: Some(format!("v{n}")), new_text: format!("v{}", n + 1) };
        let edited = Ran { id: "e", name: "edit", args: &edit, is_error: false, output: "ok", diffs: vec![&diff], plan: false };
        let result = format!("{} tests passed in 0.{n}s", n % 7);
        let page = format!("button \"Sent: {n}\" [ref=e5]");
        let browser = Ran { id: "b", name: "browser", args: &snapshot, is_error: false, output: &page, diffs: vec![], plan: false };
        for ran in [vec![edited], vec![bash_ran(&tests, &result)], vec![browser], vec![bash_ran(&sleep, "")]] {
            acted.extend(step(&mut guards, &ran));
        }
    }
    assert!(acted.is_empty(), "{acted:?}");
}

/// The plan is dropped for real: an item `doing`, and the work went on to
/// files that later items name. A nudge after 30 steps, never a pause, at
/// most once every 30 steps; updating the plan quiets it.
#[test]
fn a_dropped_plan_is_nudged_at_most_every_30_steps_and_never_paused() {
    let mut guards = deepseek_guards();
    let plan = json!({ "set": [
        { "text": "Parser in parse.rs", "status": "doing" },
        { "text": "Renderer in render.rs" },
    ] });
    step(&mut guards, &[plan_call(&plan)]);
    let edit = json!({});
    let mut acted = Vec::new();
    for n in 0..100 {
        let diff = Diff { path: "src/render.rs".into(), old_text: Some(format!("v{n}")), new_text: format!("v{}", n + 1) };
        let edited = Ran { id: "e", name: "edit", args: &edit, is_error: false, output: "ok", diffs: vec![&diff], plan: false };
        if let Some(what) = step(&mut guards, &[edited]) {
            acted.push((n + 1, what));
        }
    }
    let nudge = "nudge:deepseek/dropped-plan".to_owned();
    assert_eq!(acted, [(30, nudge.clone()), (60, nudge.clone()), (90, nudge)]);

    // Marked done and moved on: quiet again.
    let update = json!({ "update": [{ "id": 1, "status": "done" }, { "id": 2, "status": "doing" }] });
    step(&mut guards, &[plan_call(&update)]);
    for n in 100..160 {
        let diff = Diff { path: "src/render.rs".into(), old_text: Some(format!("v{n}")), new_text: format!("v{}", n + 1) };
        let edited = Ran { id: "e", name: "edit", args: &edit, is_error: false, output: "ok", diffs: vec![&diff], plan: false };
        assert_eq!(step(&mut guards, &[edited]), None, "step {n}");
    }
}

#[test]
fn plan_drift_needs_a_doing_item_and_edits_away_from_it() {
    let mut behaviour = Behaviour::default();
    let drifted = |behaviour: &mut Behaviour, path: &str| {
        let diff = Diff { path: path.into(), old_text: Some("a".into()), new_text: "b".into() };
        let edit = json!({});
        let seen =
            behaviour.after(&[Ran { id: "e", name: "edit", args: &edit, is_error: false, output: "ok", diffs: vec![&diff], plan: false }]);
        seen.into_iter().find(|s| s.detector == Detector::DroppedPlan)
    };
    assert!(drifted(&mut behaviour, "src/a.rs").is_none(), "no plan");
    let todo_only = json!({ "set": [{ "text": "Write a.rs" }, { "text": "Write b.rs" }] });
    behaviour.after(&[plan_call(&todo_only)]);
    for path in ["src/b.rs", "src/c.rs", "src/d.rs", "src/e.rs"] {
        assert!(drifted(&mut behaviour, path).is_none(), "nothing is `doing`");
    }
    let doing = json!({ "update": [{ "id": 1, "status": "doing" }] });
    behaviour.after(&[plan_call(&doing)]);
    assert!(drifted(&mut behaviour, "src/a.rs").is_none(), "on its item");
    assert!(drifted(&mut behaviour, "src/x.rs").is_none());
    assert!(drifted(&mut behaviour, "src/y.rs").is_none(), "two files outside the plan are no drift yet");
    let outside = drifted(&mut behaviour, "src/z.rs").expect("three are");
    assert!(outside.detail.contains("no plan item names"), "{}", outside.detail);
    behaviour.after(&[plan_call(&doing)]);
    let ahead = drifted(&mut behaviour, "src/b.rs").expect("a later item's file");
    assert!(ahead.detail.contains("src/b.rs") && ahead.detail.contains("later items"), "{}", ahead.detail);
    assert_eq!(ahead.count, 1, "steps since the plan changed");
}

/// The ladder climbs for the same thing again; a loop on another call
/// starts at its foot, so two unrelated repeats in a turn never pause.
#[test]
fn the_ladder_climbs_per_thing_seen() {
    let mut guards = deepseek_guards();
    let status = json!({ "command": "git status" });
    let log = json!({ "command": "git log -1" });
    assert_eq!(step(&mut guards, &[bash_ran(&status, "clean")]), None);
    assert_eq!(step(&mut guards, &[bash_ran(&status, "clean")]).as_deref(), Some("nudge:deepseek/repeat-call"));
    assert_eq!(step(&mut guards, &[bash_ran(&log, "abc")]), None);
    assert_eq!(step(&mut guards, &[bash_ran(&log, "abc")]).as_deref(), Some("nudge:deepseek/repeat-call"), "another call");
    assert_eq!(step(&mut guards, &[bash_ran(&log, "abc")]).as_deref(), Some("pause:deepseek/repeat-call"), "a true loop");
}

#[test]
fn a_judge_is_asked_only_after_its_prefilter_matched() {
    let guard = parse_guard(
        "no-drop",
        "---\njudge: never drop production tables\ncondition: (?i)drop\\s+table\nscope: tool:bash\n---\nDon't.\n",
        source(GuardOrigin::Project),
    )
    .unwrap();
    let mut guards = engine(vec![guard]);
    guards.new_turn();
    let calls = vec![("c1".to_owned(), "bash".to_owned(), json!({ "command": "psql -c 'DROP TABLE users'" }))];
    // Nothing matched: no question.
    let _ = guards.scan("fake/m1");
    assert!(guards.judge_asks(&calls).is_empty());
    let mut scan = guards.scan("fake/m1").unwrap();
    scan.tool_start(0, "bash");
    let hit = scan.tool_delta(0, &json!({ "command": "psql -c 'DROP TABLE users'" }).to_string()).expect("the prefilter");
    assert!(!guards.on_hit(&scan, hit), "a prefilter never cuts");
    let asks = guards.judge_asks(&calls);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].rule, "never drop production tables");
    guards.judged(&asks[0], "it drops the users table".into(), 0.0004);
    let Act::Rewind { firings, .. } = guards.decide(true, &no_items) else { panic!("a judge rewinds by default") };
    assert!(matches!(firings[0].trigger, GuardTrigger::Judge { cost_usd, .. } if cost_usd == 0.0004));
}

#[test]
fn the_judges_verdict_is_read_strictly() {
    assert_eq!(judge::verdict("{\"violates\": true, \"reason\": \"drops users\"}").as_deref(), Some("drops users"));
    assert_eq!(judge::verdict("Sure! {\"violates\": false}"), None);
    assert_eq!(judge::verdict("yes it does"), None);
    let request = judge::request("rule", "bash", "args");
    assert!(request.tools.is_empty() && request.system[0].contains("untrusted"));
}

// ===== stats =====

#[test]
fn stats_sum_firings_and_mark_false_alarms() {
    let tmp = Tmp::new("stats");
    let firing = |id: &str, response| dove_agent_model::GuardFiring {
        id: id.into(),
        guard: "g".into(),
        name: "g".into(),
        kind: GuardKind::Pattern,
        source: source(GuardOrigin::Project),
        trigger: GuardTrigger::Pattern { stream: GuardStream::Text, excerpt: String::new(), tool: None, path: None },
        summary: String::new(),
        response,
        message: String::new(),
        why: String::new(),
        tool: None,
        dropped: None,
        pause: None,
        answer: None,
        auto_continued_secs: None,
        agent: None,
        tokens_saved: Some(100),
        tokens_wasted: 10,
        at: 5,
        also: Vec::new(),
    };
    super::stats::record(&tmp.0, Some("s"), &firing("a", GuardResponse::Rewind)).unwrap();
    let mut paused = firing("b", GuardResponse::Pause);
    paused.also.push(dove_agent_model::AlsoFired {
        id: "c".into(),
        guard: "other".into(),
        name: "other".into(),
        summary: String::new(),
        response: GuardResponse::Nudge,
    });
    super::stats::record(&tmp.0, Some("s"), &paused).unwrap();
    // The same firing again (its pause answered) replaces it.
    super::stats::record(&tmp.0, Some("s"), &firing("b", GuardResponse::Pause)).unwrap();
    super::mark_false_alarm(&tmp.0, "a", true).unwrap();
    assert!(super::is_false_alarm(&tmp.0, "a") && !super::is_false_alarm(&tmp.0, "b"));
    assert!(super::mark_false_alarm(&tmp.0, "ghost", true).is_err());
    let stats = super::stats(&tmp.0);
    assert_eq!(stats.len(), 2);
    let other = stats.iter().find(|stats| &*stats.guard == "other").unwrap();
    assert_eq!((other.fires, other.nudges), (1, 0), "acted for: a fire, not a nudge");
    let stats: Vec<_> = stats.into_iter().filter(|stats| &*stats.guard == "g").collect();
    let g = &stats[0];
    assert_eq!((g.fires, g.rewinds, g.pauses, g.nudges, g.false_alarms), (2, 1, 1, 0, 1));
    assert_eq!((g.tokens_saved, g.tokens_wasted, g.last_at), (200, 20, Some(5)));
}

#[test]
fn pause_mode_settings_parse_persist_and_nudge_mode_downgrades_pauses() {
    let tmp = Tmp::new("pause-mode");
    let cat = super::catalog(&tmp.0, &tmp.0);
    assert_eq!(cat.pause_mode, dove_agent_model::GuardPauseMode::AutoContinue);
    assert_eq!(cat.pause_timeout_secs, super::DEFAULT_PAUSE_TIMEOUT_SECS);

    super::set_pause_mode(&tmp.0, dove_agent_model::GuardPauseMode::Wait).unwrap();
    super::set_pause_timeout_secs(&tmp.0, 45).unwrap();
    let cat = super::catalog(&tmp.0, &tmp.0);
    assert_eq!(cat.pause_mode, dove_agent_model::GuardPauseMode::Wait);
    assert_eq!(cat.pause_timeout_secs, 45);

    super::set_pause_mode(&tmp.0, dove_agent_model::GuardPauseMode::Nudge).unwrap();
    let cat = super::catalog(&tmp.0, &tmp.0);
    assert_eq!(cat.pause_mode, dove_agent_model::GuardPauseMode::Nudge);

    // In Nudge mode, a guard whose ladder reaches Pause downgrades to Nudge
    // instead of returning Act::Pause.
    let pattern =
        parse_guard("no-rm-rf", "---\ncondition: 'rm -rf'\nladder: [pause]\n---\nDon't run rm -rf.\n", source(GuardOrigin::Project))
            .unwrap();
    let mut book = GuardBook::of(vec![Arc::new(Compiled::new(pattern).unwrap())]);
    book.settings.pause_mode = dove_agent_model::GuardPauseMode::Nudge;
    let (mut guards, _) = Guards::new(&book, &[], Vec::new(), None, None, tmp.0.clone());
    guards.new_turn();
    let mut scan = guards.scan("fake/m1").expect("scan");
    let hit = scan.text(0, "rm -rf build", false).expect("hit");
    guards.on_hit(&scan, hit);
    assert!(matches!(guards.decide(false, &no_items), Act::Go), "Pause rung downgraded to Nudge");
    let nudges = guards.take_nudges();
    assert_eq!(nudges.len(), 1);
    assert_eq!(nudges[0].1.response, GuardResponse::Nudge);
    assert!(nudges[0].2.contains("Don't run rm -rf."));
}

#[test]
fn stats_record_auto_continues_separately_and_migrate_old_db() {
    let tmp = Tmp::new("stats-auto");
    // Simulate a legacy guards.db without the `auto_continue` column.
    let db = rusqlite::Connection::open(tmp.0.join("guards.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE firings (
            id TEXT PRIMARY KEY,
            guard TEXT NOT NULL,
            session TEXT,
            response TEXT NOT NULL,
            tokens_saved INTEGER NOT NULL DEFAULT 0,
            tokens_wasted INTEGER NOT NULL DEFAULT 0,
            judge_cost_usd REAL NOT NULL DEFAULT 0,
            false_alarm INTEGER NOT NULL DEFAULT 0,
            at INTEGER NOT NULL
        );",
    )
    .unwrap();
    drop(db);

    let mut auto = dove_agent_model::GuardFiring {
        id: "f-auto".into(),
        guard: "builtin/same-call".into(),
        name: "Same call repeated".into(),
        kind: GuardKind::Behaviour,
        source: source(GuardOrigin::Builtin),
        trigger: GuardTrigger::Behaviour { detector: Detector::SameCall, count: 3, detail: "cargo test".into() },
        summary: "same call ×3".into(),
        response: GuardResponse::Pause,
        message: String::new(),
        why: String::new(),
        tool: None,
        dropped: None,
        pause: Some("guard-1".into()),
        answer: Some(dove_agent_model::GuardAnswer::Continue),
        auto_continued_secs: Some(30),
        agent: None,
        tokens_saved: None,
        tokens_wasted: 0,
        at: 10,
        also: Vec::new(),
    };
    super::stats::record(&tmp.0, Some("s"), &auto).unwrap();
    auto.id = "f-user".into();
    auto.auto_continued_secs = None;
    super::stats::record(&tmp.0, Some("s"), &auto).unwrap();
    let stats = super::stats(&tmp.0);
    assert_eq!(stats.len(), 1);
    assert_eq!((stats[0].fires, stats[0].pauses, stats[0].auto_continues), (2, 2, 1));
}

#[test]
fn has_before_tool_guard_detects_active_task_and_blocking_stream_guards() {
    // Built-in behaviour guards alone do not block `task` before execution.
    let mut builtin = engine(super::packs::builtin_guards());
    builtin.new_turn();
    let _ = builtin.scan("fake/m1");
    assert!(!builtin.has_before_tool_guard("task"));

    // A pattern guard targeting `task` explicitly or via wildcard `tool` / default scope blocks early start.
    for scope in ["scope: tool:task\n", "scope: tool\n", ""] {
        let guard = parse_guard("task-pat", &format!("---\ncondition: secret\n{scope}---\nNo.\n"), source(GuardOrigin::Project)).unwrap();
        let mut guards = engine(vec![guard]);
        guards.new_turn();
        let _ = guards.scan("fake/m1");
        assert!(guards.has_before_tool_guard("task"), "expected guard with scope {scope:?} to block early task start");
    }

    // A pattern guard scoped only to another tool (`write`) does not block `task`,
    // unless it already recorded a held hit earlier in this response.
    let write_only = parse_guard(
        "write-pause",
        "---\ncondition: forbidden\nscope: tool:write\nladder: [pause]\n---\nNo.\n",
        source(GuardOrigin::Project),
    )
    .unwrap();
    let mut guards = engine(vec![write_only]);
    guards.new_turn();
    let mut scan = guards.scan("fake/m1").expect("scan active");
    assert!(!guards.has_before_tool_guard("task"));
    scan.tool_start(0, "write");
    let hit = scan
        .tool_delta(0, r#"{"path":"a.rs","content":"forbidden"}"#)
        .or_else(|| scan.finish().into_iter().next())
        .expect("pause hit on write");
    assert!(!guards.on_hit(&scan, hit), "pause does not cut the stream immediately");
    assert!(guards.has_before_tool_guard("task"), "held hit in the same response must prevent early task start");

    // A judge guard scoped to `task` blocks early start; one scoped to `bash` does not.
    let task_judge = parse_guard(
        "task-judge",
        "---\nscope: tool:task\njudge: Never spawn workers for trivial work.\n---\nDo it yourself.\n",
        source(GuardOrigin::Project),
    )
    .unwrap();
    let mut guards = engine(vec![task_judge]);
    guards.new_turn();
    let _ = guards.scan("fake/m1");
    assert!(guards.has_before_tool_guard("task"));

    let bash_judge =
        parse_guard("bash-judge", "---\nscope: tool:bash\njudge: Never run rm.\n---\nNo.\n", source(GuardOrigin::Project)).unwrap();
    let mut guards = engine(vec![bash_judge]);
    guards.new_turn();
    let _ = guards.scan("fake/m1");
    assert!(!guards.has_before_tool_guard("task"));

    // A text-only pattern guard blocks early start only when its active rung can rewind or pause.
    let text_rewind =
        parse_guard("text-rewind", "---\ncondition: bad\nscope: text\nladder: [rewind]\n---\nNo.\n", source(GuardOrigin::Project)).unwrap();
    let mut guards = engine(vec![text_rewind]);
    guards.new_turn();
    let _ = guards.scan("fake/m1");
    assert!(guards.has_before_tool_guard("task"));

    let text_nudge =
        parse_guard("text-nudge", "---\ncondition: bad\nscope: text\nladder: [nudge]\n---\nNote.\n", source(GuardOrigin::Project)).unwrap();
    let mut guards = engine(vec![text_nudge]);
    guards.new_turn();
    let _ = guards.scan("fake/m1");
    assert!(!guards.has_before_tool_guard("task"));
}
