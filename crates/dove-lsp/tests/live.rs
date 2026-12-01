//! Each language's server, installed for real the way dove's Install button
//! does it, started and asked about a small file: it must report a problem
//! in it, or answer a hover or a completion.
//!
//! These download servers (and Node.js) from the internet, so they are
//! ignored by default:
//!
//! ```text
//! cargo test -p dove-lsp --test live -- --ignored            # all
//! cargo test -p dove-lsp --test live -- --ignored json yaml  # some
//! ```
//!
//! Everything goes into `<target>/tmp/lsp-live/servers`, kept between runs;
//! Node.js is dove's own even when there's one on PATH. Go and Python come
//! from PATH, for gopls and pylsp.

use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use dove_lsp::{
    Backoff, Event, LanguageServer, ServerConfig,
    install::{self, Http},
    locate::{self, Custom, Machine},
    lsp_types::{CompletionResponse, Position},
    path_to_uri, uri_to_path,
    registry::registry,
};

/// How long a server may take to start and report.
const PATIENCE: Duration = Duration::from_secs(90);

/// Programs on PATH, but never a server (so dove's own install is what
/// runs) nor Node.js (so dove's own is installed too).
fn which(program: &str) -> Option<PathBuf> {
    if !matches!(program, "go" | "python" | "python3") {
        return None;
    }
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ""] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| {
        exts.iter().map(|ext| dir.join(format!("{program}{ext}"))).find(|path| path.is_file())
    })
}

/// What to ask of the server about the sample.
enum Expect {
    /// A diagnostic whose message contains this.
    Problem(&'static str),
    /// A hover at this position whose text contains this.
    Hover(u32, u32, &'static str),
    /// A completion at this position offering this label.
    Completes(u32, u32, &'static str),
}

fn check(language: &str, file: &str, text: &str, expectations: &[Expect]) {
    let registry = registry();
    let language = registry.language(language).unwrap();
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lsp-live");
    let servers = home.join("servers");
    let machine = Machine {
        which: &which,
        run: &|program: &Path, args: &[String]| install::probe(program, args, Duration::from_secs(20)),
        servers_dir: Some(servers.clone()),
        platform: dove_lsp::registry::platform(),
    };

    let found = match locate::locate(registry, language, &machine, &Custom::default()) {
        Some(found) => found,
        None => {
            let server = registry.servers_of(language).find(|server| install::plan(registry, server, &machine).is_ok()).unwrap();
            let plan = install::plan(registry, server, &machine).unwrap();
            println!("{}: {}", language.id, plan.describe());
            let mut last = String::new();
            install::execute(&plan, server, &Http, &mut |progress| {
                if progress.fraction.is_none() && progress.message != last {
                    println!("  {}", progress.message);
                    last = progress.message;
                }
            }, &AtomicBool::new(false))
            .unwrap();
            locate::locate(registry, language, &machine, &Custom::default()).expect("found after installing")
        }
    };
    let server = registry.server(&found.server).unwrap();
    println!("{}: {} {}", language.id, found.program.display(), found.args.join(" "));

    let project = home.join("projects").join(&language.id);
    let path = project.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // A project, as dove opens them (marksman checks links only in one).
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::write(&path, text).unwrap();
    let (server_handle, events) = LanguageServer::start(ServerConfig {
        name: server.id.clone(),
        program: found.program.clone(),
        args: found.args.clone(),
        root: project.clone(),
        initialization_options: server.initialization_options.clone(),
        settings: server.workspace_settings(Some(&servers)),
        backoff: Backoff::default(),
    })
    .unwrap();
    let deadline = Instant::now() + PATIENCE;
    let next = || smol::block_on(async {
        smol::future::or(async { events.recv().await.ok() }, async {
            smol::Timer::at(deadline).await;
            None
        })
        .await
    });
    loop {
        match next() {
            Some(Event::Started(_)) => break,
            Some(Event::Crashed { reason, .. } | Event::Failed(reason)) => panic!("{}: {reason}", server.id),
            Some(_) => {}
            None => panic!("{} didn't start", server.id),
        }
    }
    let client = server_handle.client().unwrap();
    let uri = path_to_uri(&path);
    let file_name = path.file_name().unwrap().to_str().unwrap();
    client.did_open(uri.clone(), language.document_id(file_name), 1, text.to_owned()).unwrap();

    for expect in expectations {
        match expect {
            Expect::Problem(wanted) => loop {
                match next() {
                    // Servers spell the URI their own way (`c%3A`).
                    Some(Event::Diagnostics(params)) if uri_to_path(&params.uri).as_deref() == Some(path.as_path()) => {
                        let messages: Vec<&str> = params.diagnostics.iter().map(|d| d.message.as_str()).collect();
                        println!("  problems: {messages:?}");
                        if messages.iter().any(|message| message.contains(wanted)) {
                            break;
                        }
                    }
                    Some(Event::Crashed { reason, .. } | Event::Failed(reason)) => panic!("{}: {reason}", server.id),
                    Some(_) => {}
                    None => panic!("{}: no problem saying {wanted:?}", server.id),
                }
            },
            Expect::Hover(line, character, wanted) => {
                let hover = retry(|| smol::block_on(client.hover(uri.clone(), Position::new(*line, *character))).ok().flatten());
                let text = serde_json::to_string(&hover.contents).unwrap();
                println!("  hover: {}", &text[..text.len().min(160)]);
                assert!(text.contains(wanted), "{}: hover {text} lacks {wanted:?}", server.id);
            }
            Expect::Completes(line, character, wanted) => {
                let labels = retry(|| {
                    let response = smol::block_on(client.completion(uri.clone(), Position::new(*line, *character), None)).ok()??;
                    let items = match response {
                        CompletionResponse::Array(items) => items,
                        CompletionResponse::List(list) => list.items,
                    };
                    let labels: Vec<String> = items.into_iter().map(|item| item.label).collect();
                    labels.iter().any(|label| label.contains(wanted)).then_some(labels)
                });
                println!("  completions: {} ({:?}…)", labels.len(), &labels[..labels.len().min(6)]);
            }
        }
    }
    server_handle.shutdown();
    server_handle.wait_stopped(Duration::from_secs(10));
}

/// Ask again until there's an answer: a server may still be loading.
fn retry<T>(mut ask: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(answer) = ask() {
            return answer;
        }
        assert!(Instant::now() < deadline, "no answer");
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
#[ignore = "downloads servers"]
fn json() {
    check(
        "json",
        "package.json",
        "{\n  \"name\": 1,\n  \"version\": \"1.0.0\"\n}\n",
        &[Expect::Problem("Incorrect type"), Expect::Hover(1, 4, "name"), Expect::Completes(2, 0, "description")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn dove_launch_json() {
    check(
        "json",
        ".dove/launch.json",
        "{\n  \"configurations\": [{ \"name\": \"app\", \"type\": \"gdb\" }]\n}\n",
        &[Expect::Problem("Value is not accepted"), Expect::Hover(1, 6, "Debug pane")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn css() {
    check(
        "css",
        "site.css",
        "a {\n  colr: red;\n  color: blue;\n}\n",
        &[Expect::Problem("Unknown property"), Expect::Hover(2, 3, "color"), Expect::Completes(2, 2, "color")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn scss() {
    check("css", "theme.scss", "$accent: red;\na {\n  b { colr: $accent; }\n}\n", &[Expect::Problem("Unknown property")]);
}

#[test]
#[ignore = "downloads servers"]
fn html() {
    check(
        "html",
        "index.html",
        "<!DOCTYPE html>\n<html>\n<body>\n<div>hi</div>\n<style>a { colr: red }</style>\n</body>\n</html>\n",
        &[Expect::Problem("Unknown property"), Expect::Hover(3, 2, "div"), Expect::Completes(3, 1, "section")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn yaml() {
    check(
        "yaml",
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n    stepz: []\n",
        &[Expect::Problem("not allowed"), Expect::Hover(3, 6, "type of machine")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn toml() {
    check(
        "toml",
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \nedition = \"2024\"\n",
        &[Expect::Problem("expected"), Expect::Hover(1, 1, "name"), Expect::Completes(4, 0, "dependencies")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn markdown() {
    check(
        "markdown",
        "README.md",
        "# Title\n\n## Usage\n\nSee [usage](#usage) and [the guide](guide.md).\n",
        &[Expect::Problem("guide.md"), Expect::Completes(4, 13, "Usage"), Expect::Hover(4, 6, "Usage")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn shell() {
    check("shell", "build.sh", "#!/bin/bash\necho hi\n", &[Expect::Completes(1, 1, "echo")]);
}

#[test]
#[ignore = "downloads servers"]
fn dockerfile() {
    check("dockerfile", "Dockerfile", "RUN echo hi\nFROM alpine\n", &[Expect::Problem("FROM"), Expect::Hover(1, 1, "FROM")]);
}

#[test]
#[ignore = "downloads servers"]
fn cmake() {
    check(
        "cmake",
        "CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(demo)\nadd_executable(demo main.c)\n",
        &[Expect::Completes(2, 0, "add_library")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn lua() {
    check("lua", "main.lua", "local x = 1\nprint(y)\n", &[Expect::Problem("y"), Expect::Hover(1, 1, "print")]);
}

#[test]
#[ignore = "downloads servers"]
fn typescript() {
    check(
        "typescript",
        "index.ts",
        "const count: number = \"three\";\nconsole.log(count);\n",
        &[Expect::Problem("not assignable"), Expect::Hover(1, 9, "log")],
    );
}

#[test]
#[ignore = "downloads servers"]
fn python() {
    check("python", "main.py", "count: int = \"three\"\nprint(count)\n", &[Expect::Problem("not assignable"), Expect::Hover(1, 1, "print")]);
}

#[test]
#[ignore = "downloads servers"]
fn c() {
    check("c", "main.c", "int main(void) {\n  return missing;\n}\n", &[Expect::Problem("missing")]);
}
