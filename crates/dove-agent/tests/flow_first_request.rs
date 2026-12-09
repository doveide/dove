//! The built-in flow is today's Flock (flow-design.md §0.3): a session on it
//! sends the same first request, system prompt and tools, byte for byte, as
//! Flock did before flows. `tests/fixtures/first-request-*.json` are that
//! request as recorded at the contracts commit, with the temporary folders
//! written as `<dir>` and the machine's architecture as `<arch>`;
//! `DOVE_BLESS=1` records them again after a deliberate
//! prompt or tool change.
//!
//! Its own test binary: it points `DOVE_HOME` at an empty folder (the user's
//! skills and rules files stay out of the prompt) before anything reads it.

#![cfg(windows)]

use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use dove_agent::{Overrides, RuntimeDeps, SessionStore, preview_request};
use dove_agent_model::{FlowChoice, StartOptions};
use dove_llm::{
    Api, AuthKind, Catalog, Compat, Context, CredentialSource, ErrorClass, Model, Pricing, Provider, Providers, ResolvedAuth, StreamEvent,
    StreamOptions,
};
use serde_json::{Value, json};

struct Silent;

impl Provider for Silent {
    fn api(&self) -> Api {
        Api::AnthropicMessages
    }

    fn stream(&self, _: &Model, _: &Context, _: &StreamOptions, _: &ResolvedAuth, _: &mut dyn FnMut(StreamEvent) -> ControlFlow<()>) {
        unreachable!("a preview sends nothing")
    }
}

struct Creds;

impl CredentialSource for Creds {
    fn resolve(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
        Ok((provider == "anthropic").then(|| ResolvedAuth {
            kind: AuthKind::ApiKey,
            token: "test-key".into(),
            account_id: None,
            project_id: None,
            base_url: None,
            headers: Vec::new(),
            credential_id: Some(1),
        }))
    }

    fn report_failure(&self, _: i64, _: ErrorClass) {}
}

fn claude(id: &str, name: &str) -> Model {
    Model {
        provider: "anthropic".into(),
        id: id.into(),
        name: name.into(),
        api: Api::AnthropicMessages,
        base_url: "http://anthropic.invalid".into(),
        context_window: 200_000,
        max_tokens: 32_000,
        images: true,
        thinking: None,
        pricing: Pricing { input: 5.0, output: 25.0, cache_read: 0.5, cache_write: 6.25 },
        compat: Compat::default(),
        headers: Vec::new(),
    }
}

/// An empty home for every preview of this binary.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let home = std::env::temp_dir().join(format!("dove-flow-first-request-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    // SAFETY: set once, before any preview (or other thread of this binary)
    // reads the environment.
    unsafe { std::env::set_var(dove_home::OVERRIDE, &home) };
    home
});

/// One preview at a time: a session's root takes the bus name `Flock` only
/// while no other root of the process holds it (`Flock-2` otherwise), and
/// the name is in the prompt.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The lead's first request for `routing` and `flow`, as JSON with the
/// temporary folder written as `<dir>` and the architecture as `<arch>`.
fn first_request(routing: &str, flow: Option<FlowChoice>, case: &str) -> (Value, Option<Arc<str>>) {
    first_request_with(routing, flow, case, &[])
}

/// [`first_request`] in a project holding `files` (path, text).
fn first_request_with(routing: &str, flow: Option<FlowChoice>, case: &str, files: &[(&str, &str)]) -> (Value, Option<Arc<str>>) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let home: &Path = &HOME;
    let (text, dir, ran) = preview_in(routing, flow, case, files);
    let mut normalized = text;
    for (path, name) in [(dir.as_path(), "<dir>"), (home, "<home>")] {
        for form in [path.display().to_string(), path.display().to_string().replace('\\', "/")] {
            let escaped = serde_json::to_string(&form).unwrap();
            normalized = normalized.replace(escaped.trim_matches('"'), name);
        }
    }
    let machine = format!("Machine: {} ", std::env::consts::OS);
    normalized = normalized.replace(&format!("{machine}{}", std::env::consts::ARCH), &format!("{machine}<arch>"));
    let _ = std::fs::remove_dir_all(&dir);
    (serde_json::from_str(&normalized).unwrap(), ran)
}

/// The lead's first request (system and tools, as JSON text) in a fresh
/// project folder holding `files`, and the folder (the caller removes it).
fn preview_in(routing: &str, flow: Option<FlowChoice>, case: &str, files: &[(&str, &str)]) -> (String, PathBuf, Option<Arc<str>>) {
    let home: &Path = &HOME;
    // Inside the home: the skills and rules files walk from the project up to
    // the home and no further.
    let dir = home.join(format!("{routing}-{case}"));
    let _ = std::fs::remove_dir_all(&dir);
    let (cwd, agent_dir) = (dir.join("project"), dir.join("agent"));
    std::fs::create_dir_all(&cwd).unwrap();
    for (path, text) in files {
        let path = cwd.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(agent_dir.join("config.json"), json!({ "routing": routing }).to_string()).unwrap();
    let mut providers = Providers::default();
    providers.register(Arc::new(Silent));
    let models = vec![
        claude("claude-opus-5-5", "Claude Opus 5.5"),
        claude("claude-sonnet-5-5", "Claude Sonnet 5.5"),
        claude("claude-haiku-5-5", "Claude Haiku 5.5"),
    ];
    let deps = RuntimeDeps {
        providers: Arc::new(providers),
        catalog: Arc::new(Catalog::from_models(models)),
        creds: Arc::new(Creds),
        sessions: Arc::new(SessionStore::open(&agent_dir).unwrap()),
        mcp: None,
        agent_dir,
        overrides: Overrides::default(),
    };
    let preview = preview_request(deps, StartOptions { cwd, model: None, resume: None, flow }).unwrap();
    let text = serde_json::to_string(&json!({ "system": preview.system, "tools": preview.tools })).unwrap();
    (text, dir, preview.flow)
}

/// Two projects' first requests, as sent (nothing normalized): a project
/// with rules files and a skill, and an empty one, in other folders. Every
/// system block before the project block, and the tools, are the same
/// bytes: the head a provider caches across projects and runs. What differs
/// (the folders, the rules, the skills) comes after it.
#[test]
fn two_projects_share_the_whole_static_head_byte_for_byte() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let skill = "---\nname: deploy\ndescription: Ship the app.\n---\nRun the release script.\n";
    let (with, with_dir, _) =
        preview_in("inherit", None, "project-one", &[("AGENTS.md", "Use tabs."), (".dove/skills/deploy/SKILL.md", skill)]);
    let (empty, empty_dir, _) = preview_in("inherit", None, "other-project", &[]);
    for dir in [&with_dir, &empty_dir] {
        let _ = std::fs::remove_dir_all(dir);
    }
    let (with, empty): (Value, Value) = (serde_json::from_str(&with).unwrap(), serde_json::from_str(&empty).unwrap());
    let system = |request: &Value| -> Vec<String> { serde_json::from_value(request["system"].clone()).unwrap() };
    let (a, b) = (system(&with), system(&empty));
    let shared = dove_llm::Context::shared_system_len(&a);
    assert_eq!(shared, 2, "the static and lead blocks");
    assert_eq!(dove_llm::Context::shared_system_len(&b), shared);
    assert!(a[shared].starts_with(dove_llm::PROJECT_SYSTEM_MARKER) && a[shared].contains("Use tabs.") && a[shared].contains("deploy"));
    assert_ne!(a[shared..], b[shared..], "the projects differ after the head");
    // The head as an OpenAI-style chat request sends it: the system message, then the tools.
    let head = |system: &[String], request: &Value| {
        format!("{}{}", system[..shared].join("\n\n"), serde_json::to_string(&request["tools"]).unwrap())
    };
    let (head_a, head_b) = (head(&a, &with), head(&b, &empty));
    assert_eq!(head_a, head_b, "byte for byte");
    assert!(!head_a.contains("project-one") && !head_a.contains("other-project"));
    let system_bytes = a[..shared].join("\n\n").len();
    eprintln!("shared head: {} bytes ({system_bytes} system + {} tools)", head_a.len(), head_a.len() - system_bytes);
}

fn golden(routing: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(format!("first-request-{routing}.json"))
}

fn assert_golden(routing: &str, request: &Value, what: &str) {
    let path = golden(routing);
    if std::env::var_os("DOVE_BLESS").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(request).unwrap() + "\n").unwrap();
        return;
    }
    let recorded: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    if let Some((at, was, now)) = first_difference(&recorded, request, "") {
        panic!(
            "{what}: the first request differs from {} (DOVE_BLESS=1 records it again)\nfirst at {at}\nrecorded: {was}\nsent:     {now}",
            path.display()
        );
    }
}

/// Where `recorded` and `sent` first differ: the JSON path and both values
/// there, each cut to about 300 characters. In two strings, the values
/// start a little before the first character that differs.
fn first_difference(recorded: &Value, sent: &Value, at: &str) -> Option<(String, String, String)> {
    fn boundary(text: &str, mut i: usize) -> usize {
        i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
    let cut = |text: &str, from: usize| -> String {
        let start = boundary(text, from.saturating_sub(60));
        let end = boundary(text, start + 300);
        format!("{}{:?}{}", if start > 0 { "…" } else { "" }, &text[start..end], if end < text.len() { "…" } else { "" })
    };
    match (recorded, sent) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            keys.into_iter().find_map(|key| {
                let path = format!("{at}.{key}");
                match (a.get(key), b.get(key)) {
                    (Some(x), Some(y)) => first_difference(x, y, &path),
                    (x, y) => Some((path, cut(&format!("{x:?}"), 0), cut(&format!("{y:?}"), 0))),
                }
            })
        }
        (Value::Array(a), Value::Array(b)) => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(i, (x, y))| first_difference(x, y, &format!("{at}[{i}]")))
            .or_else(|| (a.len() != b.len()).then(|| (format!("{at}.length"), a.len().to_string(), b.len().to_string()))),
        (Value::String(a), Value::String(b)) if a != b => {
            let from = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
            Some((format!("{at} (from byte {from})"), cut(a, from), cut(b, from)))
        }
        (a, b) if a != b => Some((at.to_owned(), cut(&a.to_string(), 0), cut(&b.to_string(), 0))),
        _ => None,
    }
}

/// Today's engine (no flow chosen) sends the recorded request: the golden
/// files are current and the preview is deterministic.
#[test]
fn todays_first_request_is_the_recorded_one() {
    for routing in ["inherit", "mixed"] {
        let (request, _) = first_request(routing, None, "today");
        assert_golden(routing, &request, &format!("routing {routing}, no flow"));
    }
}

/// Guards cost nothing until one fires: a project with guard files (a
/// broken one too) and the built-in packs on sends exactly the recorded
/// first request.
#[test]
fn guards_leave_the_first_request_unchanged() {
    let files = [
        (".dove/guards/no-unwrap.md", "---\ncondition: 'unwrap\\(\\)'\nscope: tool:edit(*.rs)\n---\nReturn errors with `?`.\n"),
        (".dove/guards/no-leak.md", "---\ndescription: No leaks\ncondition: Box::leak\n---\nNever leak.\n"),
        (".dove/guards/broken.md", "---\ncondition: '(?<=x)y'\n---\nNo.\n"),
    ];
    for routing in ["inherit", "mixed"] {
        let (request, _) = first_request_with(routing, None, "guards", &files);
        assert_golden(routing, &request, &format!("routing {routing}, with guards"));
    }
}

/// Every way to land on the built-in flow sends exactly the recorded
/// request, and the session says it runs the built-in flow.
#[test]
fn the_builtin_flow_sends_todays_first_request() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dove-flow/tests/fixtures/default.dove-flow");
    for routing in ["inherit", "mixed"] {
        let cases = [("none", None), ("builtin", Some(FlowChoice::Builtin)), ("file", Some(FlowChoice::File(fixture.clone())))];
        for (case, flow) in cases {
            if routing == "mixed" && case == "file" {
                // The fixture is the built-in for `routing: inherit` (parentPicksModel false).
                continue;
            }
            let (request, ran) = first_request(routing, flow, case);
            assert_eq!(ran.as_deref(), Some(dove_flow::BUILTIN_ID), "routing {routing}, {case}: the session runs the built-in flow");
            assert_golden(routing, &request, &format!("routing {routing}, {case}"));
        }
    }
}
