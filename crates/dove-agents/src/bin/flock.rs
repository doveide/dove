//! `flock`: Flock without the IDE. Runs one prompt (and any `--then` ones
//! after it) through exactly the session the IDE starts
//! (`dove_agents::native::start_overridden`) and streams a readable
//! transcript, or one `Event` JSON per line with `--json`.
//!
//! ```text
//! flock [-p|--print] "prompt" [--cwd DIR] [--model SEL] [--role-map role=sel,...] [--flow FLOW]
//!       [--routing inherit|mixed] [--approve yolo|write|ask] [--allow-push] [--json] [--resume ID] [--max-turns N]
//!       [--compact-at TOKENS] [--keep-recent TOKENS] [--then SECONDS "prompt"]...
//! ```
//!
//! Exit code 0 when the turn finishes, 1 when it fails, 2 on bad arguments.

use std::{
    collections::HashMap,
    io::{BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use dove_agent::{ApprovalMode, Overrides, Routing, Thinking, approval::REJECT_ONCE, tools::task::format_duration};
use dove_agents::{
    model::{
        Approval, ApprovalKind, ApprovalOption, Command, Event, FlowChoice, FlowEvent, GUARD_CONTINUE, GUARD_STOP, Item, NodeState,
        NoticeLevel, RunOutcome, Session, StartOptions, Status, Subagent, ToolCall, ToolKind, ToolStatus, Usage, ask_reply,
    },
    native,
};
use dove_llm::{Effort, catalog::roles::ROLES};
use serde_json::Value;

const USAGE: &str = "\
usage: flock [-p|--print] \"prompt\" [options]

Runs one prompt with Flock, dove's agent, and prints what it does.

options:
  --cwd DIR              project directory (default: the current directory)
  --profile NAME         use an isolated profile (config, state, sessions, credentials under profiles/NAME)
  --saved-logins         with --profile or DOVE_HOME: use the sign-ins dove has saved on this computer;
                         the run can renew them, never add, remove or disable one
  --config FILE          one-shot JSONC settings overlay (repeatable; never persisted to disk)
  --model SEL            the lead's model: provider/id or @role, optionally :effort (wins over --effort)
  --effort LEVEL         how hard the session thinks: auto (low, then high once the task proves hard),
                         off, or an effort (low, medium, high, xhigh, max); default: `ai.effort` in settings.jsonc
  --role-map R=SEL,...   assign roles for this run (lead, worker, runner, reviewer)
  --flow FLOW            the Flock flow to run: a .dove-flow file, a saved flow's id or name, a flow
                         in this project's .dove/flows, `flock` (\"Default team\") for the built-in,
                         or `off` / `none` (\"No flow\") to run as a single solo agent (default: the project's)
  --routing MODE         inherit (agents use the lead's model) or mixed (tiers by role)
  --approve MODE         yolo (default), write (ask before commands), ask (ask before edits and commands);
                         with no input a paused guard continues under yolo and stops the run otherwise
  --allow-push           allow pushes and publishing (git push, gh pr create, npm publish, …) without
                         asking, even when Push or publish is Ask or Never
  --allow-unsafe-flow    run a flow even when static FlowIR verification reports hard-blocking
                         safety/liveness errors (V01 tainted sink, V03 shared worktree, V06 deadlock)
  --json                 print every event as one JSON object per line (a flow's as {\"flow\": …})
  --resume ID            continue a saved session
  --max-turns N          stop after N model requests in this prompt
  --compact-at TOKENS    condense the conversation into notes once it is larger than this
  --keep-recent TOKENS   how much of the newest conversation a condensing leaves as it is
  --then SECONDS PROMPT  once the run has settled, wait that long with the session open, then send
                         PROMPT in it (repeatable: a conversation with pauses)
  --flock-thinking LEVEL the effort a lead that hands work out thinks with (default medium; off: its own)
  --stats                print the estimated token size of the first request and exit; runs nothing,
                         so it takes no prompt
  -h, --help             show this help

environment:
  FLOCK_LOG=LEVEL        print the runtime's log lines to stderr (warn, info, debug)
  DOVE_PROFILE=NAME      default profile when --profile is not given

config:
  flock config [--cwd DIR] [--profile NAME] [--config FILE]... [--json]
                         print resolved settings with per-key provenance (default, user, profile,
                         OS, project, CLI --config overlay) and active config file paths

relay:
  flock relay [--listen ADDR:PORT]
                         let a dove without a sign-in, such as one in a container, use the Claude sign-in
                         saved on this computer: prints the relay's address and a one-time pass as JSON,
                         then passes model requests on until it is stopped (default: 127.0.0.1, a free port).
                         The other dove's models.yml needs, under `providers: anthropic:`, `auth: oauth`,
                         the pass as `apiKey` and the address followed by /anthropic as `baseUrl`

guards:
  flock guards list [--cwd DIR] [--json]
                         the guards a session in the project runs (built-in packs, .dove/guards,
                         your guards folder) and the guard files that can't be used
  flock guards test GUARD [--text TEXT | --file PATH] [--tool NAME] [--path FILE] [--model SEL]
                    [--stream text|thinking|tool] [--role NAME] [--cwd DIR]
                         check one guard (an id, or a guard file) against a sample (--text, --file,
                         or stdin); exit 0 when it matches, 1 when it doesn't
  flock guards backtest GUARD [--sessions N] [--days N] [--project] [--cwd DIR] [--json]
                         replay one guard over your saved chats (and their workers) without calling
                         a model: where it would have fired, what it would have done, and the tokens
                         and dollars it would have saved (default: the last 30 chats; --project:
                         only this project's)

sessions:
  flock sessions scan [--source pi|claude|codex|opencode|all] [--path PATH]
                      [--project] [--cwd DIR] [--json]
                         discover sessions from Pi, Claude Code, Codex, OpenCode,
                         DOVE_EXTRA_SESSION_DIRS, or a file/folder and show whether each is
                         new, updated, or imported
  flock sessions import [--source pi|claude|codex|opencode|all] [--path PATH]
                        [--project] [--cwd DIR] [--id ID]... [--no-update] [--copy]
                        [--no-backup] [--dry-run] [--json]
                         import sessions into Dove (deduplicated, searchable, and resumable)
  flock sessions list [--project] [--cwd DIR] [--source SOURCE] [--limit N] [--json]
                         list sessions saved in Dove
  flock sessions export OUTPUT [--project] [--cwd DIR] [--id ID]... [--exclude-imported] [--json]
                         export Dove sessions to a portable .jsonl bundle or a .db SQLite snapshot
  flock sessions restore INPUT [--project] [--cwd DIR] [--id ID]... [--copy] [--no-backup]
                         [--dry-run] [--json]
                         restore sessions from a Dove .jsonl backup or dove.db snapshot
";

/// The runtime's log lines on stderr, when `FLOCK_LOG` names a level.
struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
    }

    fn flush(&self) {}
}

fn init_log() {
    let level = std::env::var("FLOCK_LOG").ok().and_then(|level| level.parse::<log::LevelFilter>().ok());
    if let Some(level) = level
        && log::set_logger(&StderrLog).is_ok()
    {
        log::set_max_level(level);
    }
}

#[derive(Debug, Default, PartialEq)]
struct Cli {
    prompt: String,
    cwd: Option<PathBuf>,
    model: Option<String>,
    roles: Vec<(String, String)>,
    routing: Option<Routing>,
    approve: Option<ApprovalMode>,
    /// `--allow-push`: allow pushes and publishing without asking for this run.
    allow_push: bool,
    /// `--allow-unsafe-flow`: bypass hard-blocking FlowIR static verification errors.
    allow_unsafe_flow: bool,
    json: bool,
    resume: Option<String>,
    max_turns: Option<u32>,
    compact_at: Option<u64>,
    keep_recent: Option<u64>,
    /// Prompts sent after the first has settled, each after its pause.
    then: Vec<(Duration, String)>,
    flock_thinking: Option<Option<Effort>>,
    /// `--effort`: the session's `thinking`.
    effort: Option<Thinking>,
    stats: bool,
    /// `--flow`: a file, a saved flow's id or name, or `flock`.
    flow: Option<String>,
    /// `--profile`: isolated config/state/credentials root.
    profile: Option<String>,
    /// Repeatable `--config <file>` one-shot JSONC overlays.
    configs: Vec<PathBuf>,
    /// `--saved-logins`: the installed dove's sign-ins, not the profile's.
    saved_logins: bool,
}

#[derive(Debug, PartialEq)]
enum Parsed {
    Run(Cli),
    Help,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut cli = Cli::default();
    let mut prompt: Option<String> = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag.to_owned(), Some(value.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline.clone().or_else(|| args.next()).ok_or_else(|| format!("{name} needs a value"))
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-p" | "--print" => set_prompt(&mut prompt, value(&flag)?)?,
            "--cwd" => cli.cwd = Some(PathBuf::from(value(&flag)?)),
            "--profile" => {
                let name = value(&flag)?;
                dove_home::validate_profile_name(&name)?;
                cli.profile = Some(name);
            }
            "--config" => cli.configs.push(PathBuf::from(value(&flag)?)),
            "--model" => cli.model = Some(value(&flag)?),
            "--role-map" => cli.roles.extend(parse_role_map(&value(&flag)?)?),
            "--flow" => cli.flow = Some(value(&flag)?),
            "--routing" => {
                let mode = value(&flag)?;
                cli.routing = Some(Routing::parse(&mode).ok_or(format!("--routing is inherit or mixed, not `{mode}`"))?);
            }
            "--approve" => {
                let mode = value(&flag)?;
                cli.approve = Some(ApprovalMode::parse(&mode).ok_or(format!("--approve is yolo, write or ask, not `{mode}`"))?);
            }
            "--allow-push" => cli.allow_push = true,
            "--allow-unsafe-flow" => cli.allow_unsafe_flow = true,
            "--saved-logins" => cli.saved_logins = true,
            "--json" => cli.json = true,
            "--stats" => cli.stats = true,
            "--resume" => cli.resume = Some(value(&flag)?),
            "--max-turns" => {
                let n = value(&flag)?;
                let n: u32 = n.parse().ok().filter(|n| *n > 0).ok_or(format!("--max-turns needs a positive number, not `{n}`"))?;
                cli.max_turns = Some(n);
            }
            "--compact-at" | "--keep-recent" => {
                let n = value(&flag)?;
                let tokens: u64 =
                    n.parse().ok().filter(|n| *n > 0).ok_or(format!("{flag} needs a positive number of tokens, not `{n}`"))?;
                *(if flag == "--compact-at" { &mut cli.compact_at } else { &mut cli.keep_recent }) = Some(tokens);
            }
            "--then" => {
                let seconds = value(&flag)?;
                let pause: u64 = seconds.parse().map_err(|_| format!("--then needs seconds and a prompt, not `{seconds}`"))?;
                let text = args.next().filter(|text| !text.trim().is_empty()).ok_or("--then needs seconds and a prompt")?;
                cli.then.push((Duration::from_secs(pause), text));
            }
            "--effort" => {
                let level = value(&flag)?;
                cli.effort = Some(
                    Thinking::parse(&level)
                        .ok_or_else(|| format!("--effort is auto, off or an effort (low, medium, high, xhigh, max), not `{level}`"))?,
                );
            }
            "--flock-thinking" => {
                let level = value(&flag)?.to_lowercase();
                let effort = match level.as_str() {
                    "off" => None,
                    _ => Some(
                        serde_json::from_value(Value::String(level.clone()))
                            .map_err(|_| format!("--flock-thinking is an effort (low, medium, high) or off, not `{level}`"))?,
                    ),
                };
                cli.flock_thinking = Some(effort);
            }
            other if other.starts_with('-') && other.len() > 1 => return Err(format!("unknown option `{other}`")),
            _ => set_prompt(&mut prompt, arg)?,
        }
    }
    match prompt.filter(|prompt| !prompt.trim().is_empty()) {
        Some(_) if cli.stats => {
            return Err("--stats only estimates the first request and doesn't run a prompt; drop the prompt or --stats".into());
        }
        Some(prompt) => cli.prompt = prompt,
        None if cli.stats => {}
        None => return Err("a prompt is required".into()),
    }
    Ok(Parsed::Run(cli))
}

fn set_prompt(prompt: &mut Option<String>, text: String) -> Result<(), String> {
    if prompt.is_some() {
        return Err("only one prompt; quote it".into());
    }
    *prompt = Some(text);
    Ok(())
}

/// `runner=anthropic/claude-haiku-5-5,lead=@x,openai/gpt-5`: a piece
/// without `=` continues the previous selector's candidate list.
fn parse_role_map(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut roles: Vec<(String, String)> = Vec::new();
    for piece in text.split(',').map(str::trim).filter(|piece| !piece.is_empty()) {
        match piece.split_once('=') {
            Some((role, selector)) => {
                let role = role.trim().trim_start_matches('@');
                if !ROLES.iter().any(|(known, _)| *known == role) {
                    let known: Vec<&str> = ROLES.iter().map(|(known, _)| *known).collect();
                    return Err(format!("`{role}` isn't a role; use {}", known.join(", ")));
                }
                if selector.trim().is_empty() {
                    return Err(format!("--role-map {role}= needs a model"));
                }
                roles.push((role.to_owned(), selector.trim().to_owned()));
            }
            None => match roles.last_mut() {
                Some((_, selector)) => {
                    selector.push(',');
                    selector.push_str(piece);
                }
                None => return Err(format!("--role-map expects role=model, got `{piece}`")),
            },
        }
    }
    Ok(roles)
}

/// `flock guards …`'s flags.
#[derive(Debug, Default)]
struct GuardsCli {
    command: String,
    guard: Option<String>,
    cwd: Option<PathBuf>,
    json: bool,
    text: Option<String>,
    file: Option<PathBuf>,
    sample: dove_agent::guards::Sample,
    /// `backtest`: how many chats, how many days back, only this project's.
    sessions: Option<usize>,
    days: Option<u32>,
    project: bool,
}

fn parse_guards_args(args: Vec<String>) -> Result<GuardsCli, String> {
    let mut cli = GuardsCli::default();
    let mut args = args.into_iter();
    cli.command = args.next().ok_or("guards needs `list`, `test` or `backtest`")?;
    if !matches!(cli.command.as_str(), "list" | "test" | "backtest") {
        return Err(format!("guards needs `list`, `test` or `backtest`, not `{}`", cli.command));
    }
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag.to_owned(), Some(value.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline.clone().or_else(|| args.next()).ok_or_else(|| format!("{name} needs a value"))
        };
        match flag.as_str() {
            "--cwd" => cli.cwd = Some(PathBuf::from(value(&flag)?)),
            "--json" => cli.json = true,
            "--text" => cli.text = Some(value(&flag)?),
            "--file" => cli.file = Some(PathBuf::from(value(&flag)?)),
            "--tool" => cli.sample.tool = Some(value(&flag)?),
            "--path" => cli.sample.path = Some(PathBuf::from(value(&flag)?)),
            "--model" => cli.sample.model = Some(value(&flag)?),
            "--role" => cli.sample.role = Some(value(&flag)?),
            "--sessions" => {
                let n = value(&flag)?;
                cli.sessions = Some(n.parse().ok().filter(|n| *n > 0).ok_or_else(|| format!("--sessions takes a number, not `{n}`"))?);
            }
            "--days" => {
                let n = value(&flag)?;
                cli.days = Some(n.parse().ok().filter(|n| *n > 0).ok_or_else(|| format!("--days takes a number, not `{n}`"))?);
            }
            "--project" => cli.project = true,
            "--stream" => {
                let stream = value(&flag)?;
                cli.sample.stream = Some(match stream.as_str() {
                    "text" => dove_agents::model::GuardStream::Text,
                    "thinking" => dove_agents::model::GuardStream::Thinking,
                    "tool" => dove_agents::model::GuardStream::Tool,
                    other => return Err(format!("--stream is text, thinking or tool, not `{other}`")),
                });
            }
            other if other.starts_with('-') && other.len() > 1 => return Err(format!("unknown option `{other}`")),
            _ if cli.command != "list" && cli.guard.is_none() => cli.guard = Some(arg),
            _ => return Err(format!("unexpected `{arg}`")),
        }
    }
    if cli.command != "list" && cli.guard.is_none() {
        return Err(format!("guards {} needs a guard: its id, or a guard file", cli.command));
    }
    Ok(cli)
}

/// `flock guards list|test|backtest`: list, test, and a backtest over the
/// saved chats.
fn guards_cli(args: Vec<String>) -> ExitCode {
    let cli = match parse_guards_args(args) {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("flock: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let agent_dir = match native::agent_dir() {
        Some(dir) => dir,
        None => {
            eprintln!("flock: no configuration directory");
            return ExitCode::from(2);
        }
    };
    match run_guards(&cli, &agent_dir) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("flock: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run_guards(cli: &GuardsCli, agent_dir: &Path) -> anyhow::Result<bool> {
    use dove_agent::guards;
    use dove_agents::model::{GuardOrigin, GuardSource};
    let cwd = match &cli.cwd {
        Some(dir) => std::path::absolute(dir)?,
        None => std::env::current_dir()?,
    };
    let catalog = guards::catalog(&cwd, agent_dir);
    if cli.command == "list" {
        if cli.json {
            let list: Vec<Value> = catalog
                .guards
                .iter()
                .map(|guard| {
                    serde_json::json!({
                        "id": guard.id, "name": guard.name, "kind": guard.kind, "source": guard.source,
                        "enabled": guard.enabled, "ladder": guard.ladder, "repeat": guard.repeat.label(),
                        "description": guard.description,
                    })
                })
                .collect();
            println!("{}", serde_json::json!({ "enabled": catalog.enabled, "guards": list, "problems": catalog.problems }));
            return Ok(true);
        }
        if !catalog.enabled {
            println!("guards are off (config.json `guards.enabled`)");
        }
        for guard in &catalog.guards {
            let origin = match guard.source.origin {
                GuardOrigin::Builtin => format!("pack {}", guard.source.pack.as_deref().unwrap_or("?")),
                _ => guard.source.path.as_deref().map_or_else(String::new, |path| path.display().to_string()),
            };
            let ladder: Vec<String> = guard.ladder.iter().map(|step| format!("{step:?}").to_lowercase()).collect();
            let kind = format!("{:?}", guard.kind).to_lowercase();
            println!(
                "{} {:<28} {:<9} {:<18} {}  {}",
                if guard.enabled { "on " } else { "off" },
                guard.id,
                kind,
                ladder.join("→"),
                guard.name,
                origin
            );
        }
        for problem in &catalog.problems {
            let at = problem.path.as_deref().map_or_else(String::new, |path| format!("{}: ", path.display()));
            println!("! {at}{}", problem.error);
        }
        return Ok(true);
    }
    let wanted = cli.guard.as_deref().unwrap_or_default();
    let path = Path::new(wanted);
    let guard = if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) && path.is_file() {
        let text = std::fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
        let id = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("guard");
        let source = GuardSource { origin: GuardOrigin::Project, pack: None, path: Some(path.to_path_buf()) };
        guards::parse_guard(id, &text, source).map_err(anyhow::Error::msg)?
    } else {
        guards::find(&catalog, wanted).cloned().with_context(|| format!("no guard `{wanted}` (see `flock guards list`)"))?
    };
    if cli.command == "backtest" {
        return backtest(cli, &guard, &cwd, agent_dir);
    }
    let text = match (&cli.text, &cli.file) {
        (Some(text), _) => text.clone(),
        (None, Some(file)) => std::fs::read_to_string(file).with_context(|| format!("can't read {}", file.display()))?,
        (None, None) => std::io::read_to_string(std::io::stdin())?,
    };
    let sample = guards::Sample { text, ..cli.sample.clone() };
    let outcome = guards::test(&guard, &sample);
    for error in &outcome.errors {
        println!("! {error}");
    }
    if let Some(why) = &outcome.not_applicable {
        println!("{}: doesn't apply ({why})", guard.id);
        return Ok(false);
    }
    if outcome.matches.is_empty() {
        println!("{}: no match", guard.id);
        return Ok(false);
    }
    for found in &outcome.matches {
        println!("{}: matched `{}` at {}..{}: {}", guard.id, found.condition, found.span.start, found.span.end, found.excerpt);
    }
    Ok(true)
}

/// `flock guards backtest`: the guard replayed over the saved chats.
fn backtest(cli: &GuardsCli, guard: &dove_agent::guards::Guard, cwd: &Path, agent_dir: &Path) -> anyhow::Result<bool> {
    use dove_agent::guards::{backtest, replay::Scope};
    use dove_agents::model::GuardResponse;
    let store = dove_agent::SessionStore::open(agent_dir)?;
    let scope = Scope {
        cwd: cli.project.then(|| cwd.to_path_buf()),
        sessions: cli.sessions.unwrap_or(Scope::default().sessions),
        days: cli.days,
        skip: None,
    };
    let found = backtest::run(&store, agent_dir, guard, &scope, &std::sync::atomic::AtomicBool::new(false))?;
    let response = |response: Option<GuardResponse>| match response {
        Some(GuardResponse::Nudge) => "nudge",
        Some(GuardResponse::Rewind) => "rewind",
        Some(GuardResponse::Pause) => "pause",
        None => "judge",
    };
    if cli.json {
        let hits: Vec<Value> = found
            .hits
            .iter()
            .map(|hit| {
                serde_json::json!({
                    "id": hit.id, "session": hit.session, "title": hit.title, "agent": hit.agent, "turn": hit.turn,
                    "step": hit.step, "entry": hit.entry, "at": hit.at, "response": response(hit.response),
                    "summary": hit.summary, "excerpt": hit.excerpt, "tokensSaved": hit.tokens_saved,
                    "usdSaved": hit.usd_saved, "verdict": hit.verdict,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "guard": guard.id, "chats": found.chats, "steps": found.steps, "hits": hits,
                "tokensSaved": found.tokens_saved, "usdSaved": found.usd_saved,
            })
        );
        return Ok(true);
    }
    println!("{}: {}", guard.id, backtest::headline(&found));
    for hit in &found.hits {
        let chat = hit.title.as_deref().unwrap_or(&hit.session);
        let agent = hit.agent.as_deref().map(|agent| format!(" · {agent}")).unwrap_or_default();
        let saved = if hit.usd_saved >= 0.005 { format!(" · ~${:.2}", hit.usd_saved) } else { String::new() };
        println!("  {} · turn {} step {}{agent} · {} · {}{saved}", chat, hit.turn + 1, hit.step + 1, response(hit.response), hit.summary);
        println!("      {}", hit.excerpt.lines().next().unwrap_or_default());
    }
    Ok(true)
}

fn main() -> ExitCode {
    dove_os::process::silence_error_boxes();
    init_log();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Extract global `--profile` and `--config` flags before dispatching subcommands
    // so `flock --profile work config` and `flock config --profile work` both work.
    if let Err(err) = apply_global_config_flags(&mut args) {
        eprintln!("flock: {err}");
        return ExitCode::from(2);
    }
    if args.first().is_some_and(|first| first == "guards") {
        args.remove(0);
        return guards_cli(args);
    }
    if args.first().is_some_and(|first| first == "config") {
        args.remove(0);
        return config_cli(args);
    }
    if args.first().is_some_and(|first| first == "relay") {
        args.remove(0);
        return relay_cli(args);
    }
    if args.first().is_some_and(|first| first == "sessions") {
        args.remove(0);
        return sessions_cli(args);
    }
    let cli = match parse_args(args) {
        Ok(Parsed::Run(cli)) => cli,
        Ok(Parsed::Help) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("flock: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if cli.saved_logins {
        native::use_saved_logins();
    }
    if cli.stats {
        return match stats(&cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("flock: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("flock: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Strip `--profile` and `--config` from `args` (respecting `--` and
/// value-taking flags) and activate them process-wide before subcommands run.
/// Skips loading overlays / failing on invalid `DOVE_PROFILE` when `-h`/`--help`
/// is requested.
fn apply_global_config_flags(args: &mut Vec<String>) -> Result<(), String> {
    let mut rest = Vec::with_capacity(args.len());
    let mut profile: Option<String> = None;
    let mut configs: Vec<PathBuf> = Vec::new();
    let mut help_requested = false;
    let mut iter = std::mem::take(args).into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            rest.push(arg);
            rest.extend(iter);
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        match flag.as_str() {
            "-h" | "--help" => {
                help_requested = true;
                rest.push(arg);
            }
            "--profile" => {
                let name = inline.or_else(|| iter.next()).ok_or("--profile needs a value")?;
                dove_home::validate_profile_name(&name)?;
                profile = Some(name);
            }
            "--config" => {
                let path = inline.or_else(|| iter.next()).ok_or("--config needs a file path")?;
                configs.push(PathBuf::from(path));
            }
            // Value-taking flags across `flock`, `flock guards`, `flock config`, and `flock sessions`:
            // pass their argument(s) through verbatim without interpreting them as global flags.
            "-p" | "--print" | "--cwd" | "--model" | "--role-map" | "--flow" | "--routing" | "--approve" | "--resume" | "--max-turns"
            | "--compact-at" | "--keep-recent" | "--effort" | "--flock-thinking" | "--text" | "--file" | "--tool" | "--path" | "--role"
            | "--sessions" | "--days" | "--stream" | "--source" | "--id" | "--limit"
                if inline.is_none() =>
            {
                rest.push(arg);
                if let Some(val) = iter.next() {
                    rest.push(val);
                }
            }
            "--then" => {
                rest.push(arg);
                if inline.is_none()
                    && let Some(secs) = iter.next()
                {
                    rest.push(secs);
                }
                if let Some(prompt) = iter.next() {
                    rest.push(prompt);
                }
            }
            _ => rest.push(arg),
        }
    }
    *args = rest;
    if help_requested {
        return Ok(());
    }
    if let Some(name) = profile {
        dove_home::set_profile(&name)?;
    } else {
        dove_home::validate_env_profile()?;
    }
    if !configs.is_empty() {
        dove_config::set_cli_overlays(configs).map_err(|err| format!("{err:#}"))?;
    }
    Ok(())
}

/// `flock relay [--listen ADDR:PORT]`: pass a container's model requests on
/// with the sign-in saved here.
fn relay_cli(args: Vec<String>) -> ExitCode {
    let listen = match parse_relay_args(args) {
        Ok(listen) => listen,
        Err(error) => {
            eprintln!("flock: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    native::use_saved_logins();
    let serve = || -> anyhow::Result<()> {
        let auth = native::auth()?;
        let relay = dove_llm::auth::relay::Relay::bind(listen)?;
        println!("{}", serde_json::json!({ "url": format!("http://{}", relay.address()?), "pass": relay.pass() }));
        std::io::stdout().flush()?;
        relay.serve(auth);
        Ok(())
    };
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("flock: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn parse_relay_args(args: Vec<String>) -> Result<std::net::SocketAddr, String> {
    let mut listen = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let given = match arg.split_once('=') {
            Some(("--listen", given)) => Some(given.to_owned()),
            None if arg == "--listen" => args.next(),
            _ => return Err(format!("unexpected `{arg}`")),
        };
        let given = given.ok_or("--listen needs an address, such as 127.0.0.1:4000")?;
        listen = given.parse().map_err(|_| format!("--listen takes an address and port, such as 127.0.0.1:4000, not `{given}`"))?;
    }
    Ok(listen)
}

/// `flock config [--cwd DIR] [--json]`: inspect resolved settings and per-key
/// provenance across User/Profile, OS, Project, and CLI `--config` overlays.
fn config_cli(args: Vec<String>) -> ExitCode {
    let mut cwd: Option<PathBuf> = None;
    let mut json_out = false;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        match flag.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--cwd" => match inline.or_else(|| iter.next()) {
                Some(p) => cwd = Some(PathBuf::from(p)),
                None => {
                    eprintln!("flock config: --cwd needs a value");
                    return ExitCode::from(2);
                }
            },
            "--json" => json_out = true,
            other => {
                eprintln!("flock config: unknown option `{other}`");
                return ExitCode::from(2);
            }
        }
    }

    let project_root = cwd.or_else(|| std::env::current_dir().ok());
    if let Some(agent_dir) = native::agent_dir() {
        let _ = dove_config::agent::migrate_legacy_agent_config(&agent_dir);
    }

    let user_path = dove_config::user_settings_file();
    let user_scope = dove_config::user_layer_scope();
    let user_values = std::fs::read_to_string(&user_path)
        .ok()
        .and_then(|t| dove_config::jsonc::parse_object(&t).ok().flatten())
        .map(|mut m| {
            dove_config::migrations::migrate_in_memory(&mut m);
            m
        })
        .unwrap_or_default();

    let mut layers = vec![dove_config::ConfigLayer { scope: user_scope.clone(), values: user_values, is_project: false }];
    let mut project_path = None;
    if let Some(root) = &project_root {
        let pf = dove_config::project_settings_file(root);
        if pf.exists() {
            let pvals =
                std::fs::read_to_string(&pf).ok().and_then(|t| dove_config::jsonc::parse_object(&t).ok().flatten()).unwrap_or_default();
            layers.push(dove_config::ConfigLayer { scope: dove_config::LayerScope::Project(pf.clone()), values: pvals, is_project: true });
            project_path = Some(pf);
        }
    }
    layers.extend(dove_config::cli_overlay_layers());

    // Collect every key present across all active layers plus core agent keys.
    let mut all_keys = std::collections::BTreeSet::new();
    for layer in &layers {
        for k in layer.values.keys() {
            if !dove_config::diagnostics::is_os_block(k) && !dove_config::diagnostics::is_language_block(k) && k != "schema_version" {
                all_keys.insert(k.clone());
            }
        }
        let os_key = format!("os.{}", dove_config::current_os());
        if let Some(os_map) = layer.values.get(&os_key).and_then(Value::as_object) {
            for k in os_map.keys() {
                all_keys.insert(k.clone());
            }
        }
    }

    let ctx = dove_config::ResolveContext::default();
    let mut rows = Vec::new();
    for key in all_keys {
        let merge = if key == dove_config::agent::keys::ALLOWED_COMMANDS || key == "files.hide" {
            dove_config::MergeStrategy::ExtendingVec
        } else {
            dove_config::registered_specs().find(|s| s.id == key).map_or(dove_config::MergeStrategy::Replace, |s| s.merge)
        };
        let entry = dove_config::SchemaEntry {
            id: key.clone(),
            description: String::new(),
            default: Value::Null,
            kind: dove_config::SchemaKind::Any,
            merge,
            project_allowed: true,
            trust_gated: false,
            legacy: None,
            dynamic_enum: None,
        };
        let resolved = dove_config::resolve_key(&entry, &layers, &ctx);
        rows.push((key, resolved));
    }

    if json_out {
        let entries: Vec<Value> = rows
            .iter()
            .map(|(k, r)| {
                serde_json::json!({
                    "key": k,
                    "value": r.value,
                    "source": r.source.badge(),
                    "path": r.source.path().map(|p| p.display().to_string()),
                })
            })
            .collect();
        let doc = serde_json::json!({
            "profile": dove_home::active_profile(),
            "settings_file": user_path.display().to_string(),
            "project_file": project_path.as_ref().map(|p| p.display().to_string()),
            "cli_overlays": dove_config::cli_overlays().into_iter().map(|(p, _)| p.display().to_string()).collect::<Vec<_>>(),
            "resolved": entries,
        });
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    } else {
        println!("profile: {}", dove_home::active_profile().as_deref().unwrap_or("default"));
        println!("settings: {}", user_path.display());
        if let Some(pf) = &project_path {
            println!("project:  {}", pf.display());
        }
        for (p, _) in dove_config::cli_overlays() {
            println!("overlay:  {}", p.display());
        }
        if rows.is_empty() {
            println!("\n(all settings at defaults)");
        } else {
            println!();
            for (k, r) in &rows {
                let loc = r.source.path().map(|p| format!(" ({})", p.display())).unwrap_or_default();
                println!("  {k:<32} = {}  [{}{loc}]", r.value, r.source.badge());
            }
        }
    }
    ExitCode::SUCCESS
}

/// `flock sessions scan|import|list|export|restore` flags.
#[derive(Debug, Default)]
struct SessionsCli {
    command: String,
    sources: Vec<dove_agents::sessions::SourceKind>,
    path: Option<PathBuf>,
    positional: Option<PathBuf>,
    cwd: Option<PathBuf>,
    project: bool,
    ids: Vec<String>,
    no_update: bool,
    copy: bool,
    no_backup: bool,
    exclude_imported: bool,
    dry_run: bool,
    limit: Option<usize>,
    json: bool,
}

fn parse_sources_arg(raw: &str) -> Result<Vec<dove_agents::sessions::SourceKind>, String> {
    use dove_agents::sessions::SourceKind;
    let mut out = Vec::new();
    for piece in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if piece.eq_ignore_ascii_case("all") {
            for kind in SourceKind::ALL_EXTERNAL {
                if !out.contains(&kind) {
                    out.push(kind);
                }
            }
            continue;
        }
        let kind = SourceKind::parse(piece).ok_or_else(|| format!("unknown source `{piece}`; use pi, claude, codex, opencode, or all"))?;
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    if out.is_empty() {
        return Err("--source needs at least one source (pi, claude, codex, opencode, or all)".into());
    }
    Ok(out)
}

fn parse_sessions_args(args: Vec<String>) -> Result<SessionsCli, String> {
    let mut cli = SessionsCli::default();
    let mut iter = args.into_iter();
    let Some(cmd) = iter.next() else {
        return Err("sessions needs `scan`, `import`, `list`, `export`, or `restore`".into());
    };
    if matches!(cmd.as_str(), "-h" | "--help") {
        cli.command = "help".into();
        return Ok(cli);
    }
    if !matches!(cmd.as_str(), "scan" | "import" | "list" | "export" | "restore") {
        return Err(format!("sessions needs `scan`, `import`, `list`, `export`, or `restore`, not `{cmd}`"));
    }
    cli.command = cmd;
    while let Some(arg) = iter.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline.clone().or_else(|| iter.next()).ok_or_else(|| format!("{name} needs a value"))
        };
        match flag.as_str() {
            "-h" | "--help" => {
                cli.command = "help".into();
                return Ok(cli);
            }
            "--source" => {
                for s in parse_sources_arg(&value(&flag)?)? {
                    if !cli.sources.contains(&s) {
                        cli.sources.push(s);
                    }
                }
            }
            "--path" => cli.path = Some(PathBuf::from(value(&flag)?)),
            "--cwd" => cli.cwd = Some(PathBuf::from(value(&flag)?)),
            "--project" => cli.project = true,
            "--id" => cli.ids.push(value(&flag)?),
            "--no-update" => cli.no_update = true,
            "--update" => cli.no_update = false,
            "--copy" => cli.copy = true,
            "--no-backup" => cli.no_backup = true,
            "--exclude-imported" => cli.exclude_imported = true,
            "--dry-run" => cli.dry_run = true,
            "--json" => cli.json = true,
            "--limit" => {
                let raw = value(&flag)?;
                let n: usize =
                    raw.parse().ok().filter(|n| *n > 0).ok_or_else(|| format!("--limit needs a positive number, not `{raw}`"))?;
                cli.limit = Some(n);
            }
            other if other.starts_with('-') && other.len() > 1 => return Err(format!("unknown option `{other}`")),
            _ if matches!(cli.command.as_str(), "export" | "restore") && cli.positional.is_none() => {
                cli.positional = Some(PathBuf::from(arg));
            }
            _ => return Err(format!("unexpected `{arg}`")),
        }
    }
    if cli.command == "export" && cli.positional.is_none() {
        return Err("sessions export needs an output file path (.jsonl or .db)".into());
    }
    if cli.command == "restore" && cli.positional.is_none() && cli.path.is_none() {
        return Err("sessions restore needs an input backup path (.jsonl or .db)".into());
    }
    Ok(cli)
}

fn sessions_cli(args: Vec<String>) -> ExitCode {
    let cli = match parse_sessions_args(args) {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("flock: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if cli.command == "help" {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run_sessions(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("flock sessions {}: {error:#}", cli.command);
            ExitCode::FAILURE
        }
    }
}

fn run_sessions(cli: &SessionsCli) -> anyhow::Result<()> {
    use dove_agents::sessions::{self, ExportOptions, ImportOptions, SourceKind, matches_project};

    let project_roots = if cli.project {
        let cwd = match &cli.cwd {
            Some(dir) => std::path::absolute(dir)?,
            None => std::env::current_dir()?,
        };
        vec![cwd]
    } else {
        Vec::new()
    };

    let sources: Vec<SourceKind> = if cli.sources.is_empty() { SourceKind::ALL_EXTERNAL.to_vec() } else { cli.sources.clone() };

    match cli.command.as_str() {
        "scan" => {
            let mut report = match &cli.path {
                Some(path) => sessions::scan_path(path)?,
                None => sessions::scan_external(&sources)?,
            };
            if !project_roots.is_empty() {
                report.sessions.retain(|s| matches_project(&s.cwd, &project_roots));
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            for warning in &report.warnings {
                eprintln!("! {warning}");
            }
            if report.sessions.is_empty() {
                println!("No external sessions found.");
                return Ok(());
            }
            println!("Found {} session(s):", report.sessions.len());
            for s in &report.sessions {
                let status = s.sync_status.label();
                println!(
                    "  [{:<8}] [{:<17}] {:<12} {:>3} msg  {}  ({})",
                    s.source.short_label(),
                    status,
                    s.source_id.chars().take(12).collect::<String>(),
                    s.message_count,
                    s.display_title(),
                    s.cwd.display()
                );
            }
            Ok(())
        }
        "import" | "restore" => {
            let custom_path =
                if cli.command == "restore" { cli.positional.as_deref().or(cli.path.as_deref()) } else { cli.path.as_deref() };
            let mut report = match custom_path {
                Some(path) => sessions::scan_path(path)?,
                None => sessions::scan_external(&sources)?,
            };
            if !project_roots.is_empty() {
                report.sessions.retain(|s| matches_project(&s.cwd, &project_roots));
            }
            if !cli.ids.is_empty() {
                report.sessions.retain(|s| cli.ids.iter().any(|wanted| s.source_id.starts_with(wanted.as_str())));
            }
            let options = ImportOptions {
                update_existing: !cli.no_update,
                import_as_copy: cli.copy,
                auto_backup: !cli.no_backup,
                dry_run: cli.dry_run,
            };
            // Unless importing copies, only pass actionable sessions (or all when dry-run/ids specified so skips are reported).
            let to_process: Vec<_> = if !cli.copy && cli.ids.is_empty() && !cli.dry_run {
                report.sessions.into_iter().filter(|s| s.sync_status.is_actionable()).collect()
            } else {
                report.sessions
            };
            let result = sessions::import(&to_process, &options)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&result)?);
                return Ok(());
            }
            if let Some(backup) = &result.backup_path {
                println!("Backup saved to {}", backup.display());
            }
            let verb = if cli.dry_run {
                "Dry run"
            } else if cli.command == "restore" {
                "Restore complete"
            } else {
                "Import complete"
            };
            println!(
                "{verb}: {} imported, {} updated, {} skipped, {} diverged, {} failed",
                result.imported, result.updated, result.skipped, result.diverged, result.failed
            );
            for item in &result.items {
                if let Some(err) = &item.error {
                    eprintln!("  ! [{}] {}: {err}", item.source.short_label(), item.title);
                } else if matches!(item.action.as_str(), "imported" | "updated" | "would_import" | "would_update") {
                    let id_note = item.session_id.as_deref().map(|id| format!(" -> {id}")).unwrap_or_default();
                    println!("  + [{}] {} ({}){id_note}", item.source.short_label(), item.title, item.action);
                }
            }
            if result.failed > 0 {
                anyhow::bail!("{} session(s) failed to import", result.failed);
            }
            Ok(())
        }
        "list" => {
            let store = native::sessions()?;
            let mut chats = store.chats(cli.limit.unwrap_or(500))?;
            if !project_roots.is_empty() {
                chats.retain(|c| matches_project(&c.session.cwd, &project_roots));
            }
            if !cli.sources.is_empty() {
                chats.retain(|c| c.source.as_deref().and_then(SourceKind::parse).is_some_and(|kind| cli.sources.contains(&kind)));
            }
            if cli.json {
                let rows: Vec<Value> = chats
                    .iter()
                    .map(|c| {
                        serde_json::json!({
                            "id": c.session.id,
                            "title": c.session.title,
                            "firstPrompt": c.first_prompt,
                            "cwd": c.session.cwd.display().to_string(),
                            "model": c.model,
                            "messages": c.messages,
                            "source": c.source,
                            "createdAt": c.session.created_at,
                            "updatedAt": c.session.updated_at,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
                return Ok(());
            }
            if chats.is_empty() {
                println!("No saved Dove sessions.");
                return Ok(());
            }
            for c in &chats {
                let badge = c.source.as_deref().and_then(SourceKind::parse).map_or("Dove", SourceKind::short_label);
                let title = c
                    .session
                    .title
                    .as_deref()
                    .or(c.first_prompt.as_deref())
                    .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
                    .unwrap_or("Untitled chat");
                println!(
                    "  {}  [{:<8}] {:>3} msg  {}  ({})",
                    &c.session.id[..c.session.id.len().min(12)],
                    badge,
                    c.messages,
                    title,
                    c.session.cwd.display()
                );
            }
            Ok(())
        }
        "export" => {
            let dest = cli.positional.as_ref().context("missing export destination")?;
            let options = ExportOptions { project_roots, session_ids: cli.ids.clone(), exclude_imported: cli.exclude_imported };
            let report = sessions::export(dest, &options)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            println!("Exported {} session(s) ({}, {} bytes) to {}", report.sessions, report.format, report.bytes, report.path.display());
            Ok(())
        }
        other => anyhow::bail!("unknown sessions subcommand `{other}`"),
    }
}

/// The session's directory, overrides and start options from the flags.
fn session_args(cli: &Cli) -> anyhow::Result<(PathBuf, Overrides, StartOptions)> {
    let cwd = match &cli.cwd {
        Some(dir) => std::path::absolute(dir)?,
        None => std::env::current_dir()?,
    };
    anyhow::ensure!(cwd.is_dir(), "{} isn't a directory", cwd.display());
    let overrides = Overrides {
        approval: cli.approve,
        allow_publish: cli.allow_push,
        allow_unsafe_flow: cli.allow_unsafe_flow,
        roles: cli.roles.clone(),
        routing: cli.routing,
        max_turns: cli.max_turns,
        compact_at: cli.compact_at,
        keep_recent: cli.keep_recent,
        flock_thinking: cli.flock_thinking,
        thinking: cli.effort,
        // Without dove the `debug` tool runs a session of its own.
        host_tools: vec![dove_agent::tools::debug::standalone_tool()],
        watch: Default::default(),
        ..Overrides::default()
    };
    let options = StartOptions {
        cwd: cwd.clone(),
        model: cli.model.as_deref().map(Arc::from),
        resume: cli.resume.as_deref().map(Arc::from),
        flow: match cli.flow.as_deref() {
            Some(arg) => Some(flow_choice(arg, &cwd, &native::agent_dir().context("no configuration directory")?)?),
            None => None,
        },
    };
    Ok((cwd, overrides, options))
}

/// What the Flows page calls the built-in flow.
const DEFAULT_TEAM: &str = "Default team";

/// `--flow`: a `.dove-flow` file, a saved flow (by id, or by name in any
/// case), a flow of the project in `cwd` (its `.dove/flows`, by name or
/// file name), `off`/`none`/`solo` ("No flow") for a single solo agent, or the
/// built-in Flock (`flock`, `default`, or its names in the app: "Default team",
/// "Flock (default)").
fn flow_choice(arg: &str, cwd: &Path, agent_dir: &Path) -> anyhow::Result<FlowChoice> {
    let path = Path::new(arg);
    if path.is_file() {
        return Ok(FlowChoice::File(std::path::absolute(path)?));
    }
    let name = arg.trim();
    let off = [dove_flow::OFF_ID, "none", "solo", dove_flow::default::OFF_NAME];
    if off.iter().any(|off| off.eq_ignore_ascii_case(name)) {
        return Ok(FlowChoice::Off);
    }
    let builtin = [dove_flow::BUILTIN_ID, "default", DEFAULT_TEAM, dove_flow::default::NAME];
    if builtin.iter().any(|builtin| builtin.eq_ignore_ascii_case(name)) {
        return Ok(FlowChoice::Builtin);
    }
    let store = dove_flow::FlowStore::open(agent_dir);
    let saved: Vec<_> = store
        .list()
        .into_iter()
        .filter(|flow| flow.id.as_str() != dove_flow::BUILTIN_ID && flow.id.as_str() != dove_flow::OFF_ID)
        .collect();
    if let Some(flow) = saved.iter().find(|flow| flow.id.as_str() == arg || flow.name.eq_ignore_ascii_case(name)) {
        return Ok(FlowChoice::Saved(flow.id.as_str().into()));
    }
    // The project's own flows, the nearest `.dove/flows` up from `cwd` first.
    let project_dirs: Vec<PathBuf> = cwd.ancestors().map(dove_flow::project::dir).filter(|dir| dir.is_dir()).collect();
    let project: Vec<(PathBuf, dove_flow::Flow)> =
        cwd.ancestors().flat_map(dove_flow::project::list).filter_map(|(path, flow)| Some((path, flow.ok()?))).collect();
    let stem = |path: &Path| path.file_stem().is_some_and(|stem| stem.to_string_lossy().eq_ignore_ascii_case(name));
    if let Some((path, _)) = project.iter().find(|(path, flow)| flow.name.eq_ignore_ascii_case(name) || stem(path)) {
        return Ok(FlowChoice::File(path.clone()));
    }
    let names: Vec<&str> = [dove_flow::default::OFF_NAME, DEFAULT_TEAM]
        .into_iter()
        .chain(saved.iter().map(|flow| flow.name.as_str()))
        .chain(project.iter().map(|(_, flow)| flow.name.as_str()))
        .collect();
    let project_dirs = match project_dirs.as_slice() {
        [] => format!("{} (none here)", dove_flow::project::dir(cwd).display()),
        dirs => dirs.iter().map(|dir| dir.display().to_string()).collect::<Vec<_>>().join(", "),
    };
    anyhow::bail!(
        "no Flock flow `{arg}`: not a .dove-flow file, nor a saved flow's id or name. Flows: {}. Looked in {} (saved flows) and \
         {project_dirs} (this project's); a flow of another project is passed as its file (<project>/{}/<name>.json)",
        names.join(", "),
        store.dir().display(),
        dove_flow::project::DIR,
    )
}

/// Estimated tokens (characters / 4, the context estimate's rule).
fn tokens(chars: usize) -> usize {
    chars.div_ceil(4)
}

fn tool_tokens(spec: &dove_llm::ToolSpec) -> usize {
    tokens(spec.name.len() + spec.description.len() + spec.parameters.to_string().len())
}

/// `--stats`: the first request's size, by part.
fn stats(cli: &Cli) -> anyhow::Result<()> {
    let (cwd, overrides, options) = session_args(cli)?;
    let preview = native::preview(options, overrides)?;
    println!("First request of a new Flock session in {} (estimated tokens = characters / 4)", cwd.display());
    let system: Vec<usize> = preview.system.iter().map(|block| tokens(block.len())).collect();
    let names = ["static prompt", "project block (rules, MCP notes and table)"];
    println!("\nsystem prompt: {}", system.iter().sum::<usize>());
    for (n, size) in system.iter().enumerate() {
        println!("  {:<44} {size:>7}", names.get(n).copied().unwrap_or("agent block (role or flock)"));
    }
    let mut builtin: Vec<(usize, &str)> = Vec::new();
    let mut mcp: Vec<(usize, &str)> = Vec::new();
    for spec in &preview.tools {
        let size = tool_tokens(spec);
        if spec.name.starts_with("mcp_") { mcp.push((size, &spec.name)) } else { builtin.push((size, &spec.name)) }
    }
    builtin.sort_unstable_by(|a, b| b.cmp(a));
    println!("\nbuilt-in tools: {} ({} tools)", builtin.iter().map(|(size, _)| size).sum::<usize>(), builtin.len());
    for (size, name) in &builtin {
        println!("  {name:<44} {size:>7}");
    }
    let mcp_total: usize = mcp.iter().map(|(size, _)| size).sum();
    match &preview.mcp {
        Some(info) => println!(
            "\nMCP tool schemas: {mcp_total} ({}; {} server tools, {} sent as tools)",
            if info.deferred { "deferred: routing table in the project block" } else { "direct" },
            info.server_tools,
            mcp.len()
        ),
        None => println!("\nMCP: none configured"),
    }
    let total = system.iter().sum::<usize>() + builtin.iter().map(|(size, _)| size).sum::<usize>() + mcp_total;
    println!("\ntotal: {total}");
    Ok(())
}

/// Runs the prompt and the `--then` ones; `Ok(true)` when every turn
/// finished.
fn run(cli: Cli) -> anyhow::Result<bool> {
    let (cwd, overrides, options) = session_args(&cli)?;
    let strict_flow = named_flow(&options);
    let session = native::start_overridden(options, overrides)?;
    let events = session.events();
    let mut out = Transcript::new(cli.json);
    // What a paused guard nobody answers takes: --approve, else the config's.
    let mode =
        cli.approve.or_else(|| native::agent_dir().map(|dir| dove_agent::load_defaults(&dir).approval)).unwrap_or(ApprovalMode::Yolo);
    // Under `--approve yolo` with a non-interactive stdin (CI / subprocess pipes),
    // never block waiting for terminal input on a paused guard.
    let mut answers = Answers::new(std::io::stdin().lock(), mode).unattended(mode == ApprovalMode::Yolo && !std::io::stdin().is_terminal());
    let mut outcome = drive(&session, &cli.prompt, true, strict_flow, &mut out, &mut answers)?;
    for (pause, prompt) in &cli.then {
        if !matches!(outcome, Some(Ok(()))) {
            break;
        }
        idle(&session, *pause, &mut out);
        outcome = drive(&session, prompt, false, false, &mut out, &mut answers)?;
    }
    // Let the session save and finish (titles, MCP) before reporting.
    let _ = session.send(Command::Close);
    let drain = async {
        while let Ok(event) = events.recv().await {
            let event = if cli.json { exit_event(event, outcome.as_ref()) } else { event };
            out.event(&event);
            if matches!(event, Event::Exited { .. }) {
                break;
            }
        }
    };
    smol::block_on(smol::future::or(drain, async {
        smol::Timer::after(Duration::from_secs(10)).await;
    }));
    drop(session);
    let session_id = match &cli.resume {
        Some(id) => Some(id.clone()),
        None => native::sessions()?.list_recent(&cwd, 1)?.into_iter().next().map(|info| info.id.to_string()),
    };
    out.summary(session_id.as_deref(), outcome.as_ref());
    Ok(matches!(outcome, Some(Ok(()))))
}

/// The session's `Exited` as the process ends: a run that didn't finish
/// exits 1 with why, so `--json` readers see what the shell sees.
fn exit_event(event: Event, outcome: Option<&Result<(), String>>) -> Event {
    match (event, outcome) {
        (Event::Exited { code, error }, Some(Ok(()))) => Event::Exited { code, error },
        (Event::Exited { error, .. }, Some(Err(why))) => Event::Exited { code: Some(1), error: Some(error.unwrap_or_else(|| why.clone())) },
        (Event::Exited { error, .. }, None) => {
            Event::Exited { code: Some(1), error: Some(error.unwrap_or_else(|| "the session ended before the run finished".to_owned())) }
        }
        (event, _) => event,
    }
}

/// Show what the open session does for `pause` (it keeps its cached
/// prompt alive), as a user who reads before writing again would leave it.
fn idle(session: &Session, pause: Duration, out: &mut Transcript) {
    let events = session.events();
    let until = Instant::now() + pause;
    smol::block_on(async {
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            let event = smol::future::or(async { events.recv().await.ok() }, async {
                smol::Timer::after(left).await;
                None
            });
            match event.await {
                Some(event) => out.event(&event),
                None => return,
            }
        }
    });
}

/// Whether `--flow` named a flow of the user's: one that can't run is
/// refused rather than swapped for the built-in.
fn named_flow(options: &StartOptions) -> bool {
    !matches!(options.flow, None | Some(FlowChoice::Builtin | FlowChoice::Off))
}

/// Send `prompt` (the `first` one once the session is idle), answer its
/// dialogs from `answers`, and return once the flock has settled (`None`:
/// the session ended first). With `strict_flow`, a session that loaded the
/// built-in in place of the chosen flow ends before the prompt is sent.
fn drive(
    session: &Session,
    prompt: &str,
    first: bool,
    strict_flow: bool,
    out: &mut Transcript,
    answers: &mut Answers<impl BufRead>,
) -> anyhow::Result<Option<Result<(), String>>> {
    let events = session.events();
    let send = || session.send(Command::Prompt { text: prompt.to_owned(), attachments: Vec::new() });
    let mut prompted = !first;
    if prompted {
        send()?;
    }
    let mut lead: Option<Status> = None;
    // The lead's turn began: an idle lead after that is a stopped turn.
    let mut worked = false;
    let mut agents: Vec<Subagent> = Vec::new();
    // Flock flow runs started and not finished, and how the last one ended:
    // a run goes on after its lead's turn (Report to you, the rest of the graph).
    let mut runs = 0usize;
    let mut ended: Option<RunOutcome> = None;
    // The session's start warnings: why a chosen flow can't run.
    let mut warnings: Vec<String> = Vec::new();
    while let Ok(event) = smol::block_on(events.recv()) {
        out.event(&event);
        match &event {
            Event::ItemAdded(Item::Notice { level: NoticeLevel::Warning, text, .. }) if !prompted => warnings.push(text.clone()),
            // A fallback always comes with its warning (a flow file of the
            // built-in itself loads as the built-in, with none).
            Event::Flow(FlowEvent::Loaded { flow, .. }) if strict_flow && !prompted && &**flow == dove_flow::BUILTIN_ID => {
                let why = warnings.iter().flat_map(|text| text.split("\n\n")).find(|text| text.contains("can't run"));
                if let Some(why) = why {
                    let why = why.trim_end_matches(" This chat runs Flock (default) instead.");
                    return Ok(Some(Err(format!("{why} Nothing ran: --flow names this flow, so flock doesn't run another one instead."))));
                }
            }
            // A session dove's closing cut off takes the prompt too: the
            // user goes on by hand, and the lead is told what was cut off.
            Event::Status(Status::Idle | Status::Interrupted) if !prompted => {
                prompted = true;
                send()?;
            }
            Event::Status(status) if prompted => {
                worked |= *status == Status::Working;
                lead = Some(status.clone());
            }
            Event::Subagents(list) => agents = list.clone(),
            // A resumed session runs on the mode it kept, over --approve.
            Event::ApprovalMode(Some(mode)) => answers.mode = ApprovalMode::parse(mode).unwrap_or(answers.mode),
            // One at a time, in the order they come: workers' requests
            // queue behind each other. A provider that asked to slow down
            // is waited out by itself: nothing to answer.
            Event::ApprovalRequested(approval) if waits_by_itself(approval) => {
                eprintln!("\n… {} Waiting, then going on by itself.", approval.title);
            }
            Event::ApprovalRequested(approval) => {
                let option = answers.answer(approval);
                session.send(Command::Respond { approval: approval.id.clone(), option })?;
            }
            Event::Flow(FlowEvent::RunStarted { .. }) => runs += 1,
            // One with no `RunStarted` is a resumed chat's last run, as it ended.
            Event::Flow(FlowEvent::RunFinished { outcome, .. }) if runs > 0 => {
                runs -= 1;
                ended = Some(outcome.clone());
            }
            Event::Exited { .. } => return Ok(None),
            _ => {}
        }
        if runs == 0
            && let Some(outcome) = settled(lead.as_ref(), worked, &agents)
        {
            return Ok(Some(match (outcome, &ended) {
                (Ok(()), Some(RunOutcome::Failure(reason))) => Err(format!("the flow run failed: {reason}")),
                (Ok(()), Some(RunOutcome::Stopped)) => Err("the flow run was stopped".to_owned()),
                (outcome, _) => outcome,
            }));
        }
    }
    Ok(None)
}

/// A busy provider's "Waiting on …" card ("Reverser-pause-wait-3"): the
/// agent waits it out and goes on by itself, nothing to answer.
fn waits_by_itself(approval: &Approval) -> bool {
    approval.id.contains("pause-wait-")
}

/// The run's outcome, once the lead has finished its turn (`Done` or
/// `Failed`, or `Idle` after `worked`: the turn was stopped) and no agent
/// of the flock is still starting, working or waiting for an approval:
/// background workers keep the run going after the lead's turn ends.
fn settled(lead: Option<&Status>, worked: bool, agents: &[Subagent]) -> Option<Result<(), String>> {
    let outcome = match lead? {
        Status::Done => Ok(()),
        Status::Failed(error) => Err(error.to_string()),
        Status::Idle if worked => Err("the turn was stopped".to_owned()),
        _ => return None,
    };
    let running = agents.iter().any(|agent| matches!(agent.status, Status::Starting | Status::Working | Status::NeedsYou));
    (!running).then_some(outcome)
}

/// Answers dialogs from a line reader (stdin). Once it hits EOF every
/// dialog, now and later, is answered at once: approvals are denied, `ask`
/// questions come back unanswered, and a paused guard takes the run's
/// unattended answer ([`unattended_guard`]), so the run carries on.
struct Answers<R> {
    input: R,
    closed: bool,
    /// The session's approval mode: what a paused guard nobody answers takes.
    mode: ApprovalMode,
}

impl<R: BufRead> Answers<R> {
    fn new(input: R, mode: ApprovalMode) -> Self {
        Self { input, closed: false, mode }
    }

    fn unattended(mut self, closed: bool) -> Self {
        self.closed = closed;
        self
    }

    /// The chosen option's id; never blocks once the input is closed.
    fn answer(&mut self, approval: &Approval) -> Arc<str> {
        // A question has no allow: "deny" (its Dismiss) dismisses it.
        let refuse = approval
            .options
            .iter()
            .find(|option| matches!(option.kind, ApprovalKind::RejectOnce | ApprovalKind::RejectAlways))
            .map_or_else(|| Arc::from(REJECT_ONCE), |option| option.id.clone());
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "\n? {}", approval.title);
        if let Some(detail) = &approval.detail {
            for line in detail.lines() {
                let _ = writeln!(err, "  {line}");
            }
        }
        for (n, option) in approval.options.iter().enumerate() {
            match option.kind {
                ApprovalKind::Typed => {
                    let _ = writeln!(err, "  {}) {}: type your answer instead of a number", n + 1, option.label);
                }
                _ => {
                    let _ = writeln!(err, "  {}) {}", n + 1, option.label);
                }
            }
        }
        let several = approval.options.iter().any(|option| option.kind == ApprovalKind::Pick);
        let typed = approval.options.iter().any(|option| option.kind == ApprovalKind::Typed);
        let hint = match (several, typed) {
            _ if !approval
                .options
                .iter()
                .any(|option| matches!(option.kind, ApprovalKind::Choice | ApprovalKind::Pick | ApprovalKind::Typed)) =>
            {
                "y = approve, a = always, n = deny"
            }
            (true, true) => "several as 1,3, or your own words; n = dismiss",
            (true, false) => "several as 1,3; n = dismiss",
            (false, true) => "or your own words; n = dismiss",
            (false, false) => "n = dismiss",
        };
        loop {
            if self.closed {
                // "Looks stuck" offers a hint, more tries or stop: with
                // nobody to answer, the run goes on trying as it would
                // without the card.
                if let Some(more) = approval.options.iter().find(|option| &*option.id == "more") {
                    let _ = writeln!(err, "(no answer: {})", more.label);
                    return more.id.clone();
                }
                if let Some((option, why)) = unattended_guard(approval, self.mode) {
                    let _ = writeln!(err, "(no answer: {}. {why})", option.label);
                    return option.id.clone();
                }
                let _ = writeln!(err, "(no answer: refused)");
                return refuse;
            }
            let _ = write!(err, "choose 1-{} ({hint}): ", approval.options.len());
            let _ = err.flush();
            let mut line = String::new();
            match self.input.read_line(&mut line) {
                Ok(0) | Err(_) => self.closed = true,
                Ok(_) => {
                    if let Some(option) = pick(approval, line.trim()) {
                        return option;
                    }
                }
            }
        }
    }
}

/// A paused guard's answer when no one can give it (no terminal input):
/// under yolo the run asks for nothing, so it goes on (Continue), as it
/// would in the IDE after nobody answered; a run that asks before acting
/// stops there (Stop). `None` for any other dialog. Each with why, to print.
fn unattended_guard(approval: &Approval, mode: ApprovalMode) -> Option<(&ApprovalOption, String)> {
    let option = |id: &str| approval.options.iter().find(|option| &*option.id == id);
    let (go, stop) = (option(GUARD_CONTINUE)?, option(GUARD_STOP)?);
    Some(match mode {
        ApprovalMode::Yolo => (go, "No one can answer and the run asks for nothing (--approve yolo): it goes on".to_owned()),
        mode => (stop, format!("No one can answer and the run asks before acting (--approve {}): the guard stops it", mode.name())),
    })
}

/// `2`, an option's label, or y/yes (approve), a/always (approve for the
/// session), n/no (deny), any case. An `ask` question also takes several
/// of its options as `1,3` when it allows that, and any other text as the
/// user's own answer when it has "Other…".
fn pick(approval: &Approval, answer: &str) -> Option<Arc<str>> {
    let by_kind = |kinds: &[ApprovalKind]| approval.options.iter().find(|option| kinds.contains(&option.kind));
    let by_number = |text: &str| text.trim().parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|n| approval.options.get(n));
    let option = match answer.to_ascii_lowercase().as_str() {
        "y" | "yes" => by_kind(&[ApprovalKind::AllowOnce]),
        "a" | "always" => by_kind(&[ApprovalKind::AllowAlways]),
        "n" | "no" => by_kind(&[ApprovalKind::RejectOnce, ApprovalKind::RejectAlways]),
        _ => by_number(answer).or_else(|| approval.options.iter().find(|option| option.label.eq_ignore_ascii_case(answer))),
    };
    match option {
        // "Other…" is answered with the words themselves.
        Some(option) if option.kind == ApprovalKind::Typed => None,
        Some(option) => Some(option.id.clone()),
        None if answer.contains(',') && by_kind(&[ApprovalKind::Pick]).is_some() => {
            let picked: Option<Vec<&str>> = answer
                .split(',')
                .map(|part| by_number(part).filter(|option| option.kind == ApprovalKind::Pick).map(|option| &*option.id))
                .collect();
            picked.map(|picked| ask_reply(&picked, None))
        }
        None if !answer.is_empty() && by_kind(&[ApprovalKind::Typed]).is_some() => Some(ask_reply(&[], Some(answer))),
        None => None,
    }
}

/// Renders events: the human transcript, or JSON lines.
struct Transcript {
    json: bool,
    /// The cursor is mid-line (streamed text without a trailing newline).
    open_line: bool,
    /// Bytes of each assistant item already printed.
    assistant: HashMap<Arc<str>, usize>,
    tools: HashMap<Arc<str>, ToolStatus>,
    subagents: Vec<Subagent>,
    usage: Usage,
    model: Option<Arc<str>>,
    /// The running flow's nodes by path, as people call them (roles, titles).
    nodes: HashMap<String, String>,
}

impl Transcript {
    fn new(json: bool) -> Self {
        Self {
            json,
            open_line: false,
            assistant: HashMap::new(),
            tools: HashMap::new(),
            subagents: Vec::new(),
            usage: Usage::default(),
            model: None,
            nodes: HashMap::new(),
        }
    }

    fn event(&mut self, event: &Event) {
        match event {
            Event::Usage(usage) => self.usage = usage.clone(),
            Event::Subagents(list) if self.json => self.subagents = list.clone(),
            Event::Models { current: Some(current), .. } if self.json => self.model = Some(current.clone()),
            _ => {}
        }
        if self.json {
            if let Some(line) = json_line(event) {
                println!("{line}");
            }
            return;
        }
        match event {
            Event::ItemAdded(Item::Assistant { id, text }) => {
                self.assistant.insert(id.clone(), 0);
                self.stream(id, text);
            }
            Event::TextDelta { id, delta } if self.assistant.contains_key(id) => {
                let printed = self.assistant[id];
                self.print_inline(delta);
                self.assistant.insert(id.clone(), printed + delta.len());
            }
            Event::ItemUpdated(Item::Assistant { id, text }) => self.stream(id, text),
            Event::ItemAdded(Item::Tool(call)) | Event::ItemUpdated(Item::Tool(call)) => self.tool(call),
            Event::ItemAdded(Item::Notice { level, text, .. }) | Event::ItemUpdated(Item::Notice { level, text, .. }) => {
                let mark = match level {
                    NoticeLevel::Info => "i",
                    NoticeLevel::Warning => "!",
                    NoticeLevel::Error => "✗",
                };
                self.line(&format!("{mark} {text}"));
            }
            Event::ItemAdded(Item::Plan { entries, .. }) | Event::ItemUpdated(Item::Plan { entries, .. }) => {
                let done = entries.iter().filter(|entry| entry.status == dove_agents::model::PlanStatus::Done).count();
                self.line(&format!("☰ plan {done}/{}", entries.len()));
            }
            Event::Subagents(list) => self.subagents(list),
            Event::Title(title) => self.line(&format!("# {title}")),
            Event::Models { current: Some(current), .. } => {
                if self.model.as_ref() != Some(current) {
                    self.model = Some(current.clone());
                    self.line(&format!("model: {current}"));
                }
            }
            Event::Status(Status::Failed(error)) => self.line(&format!("✗ failed: {error}")),
            Event::Exited { error: Some(error), .. } => self.line(&format!("✗ exited: {error}")),
            Event::Flow(flow) => self.flow(flow),
            Event::Guard(firing) => {
                let response = match (&firing.answer, firing.auto_continued_secs, firing.response) {
                    (Some(dove_agents::model::GuardAnswer::Continue), Some(0), _) => "continued automatically (no answer)".to_owned(),
                    (Some(dove_agents::model::GuardAnswer::Continue), Some(secs), _) => {
                        format!("continued after {secs}s (no answer)")
                    }
                    (Some(answer), _, _) => format!("answered {answer:?}"),
                    (None, _, dove_agents::model::GuardResponse::Nudge) => "nudged".to_owned(),
                    (None, _, dove_agents::model::GuardResponse::Rewind) => "rewound".to_owned(),
                    (None, _, dove_agents::model::GuardResponse::Pause) => "paused".to_owned(),
                };
                self.line(&format!("⛨ guard {}: {} · {response}", firing.name, firing.summary));
            }
            Event::GuardProblems(problems) => {
                for problem in problems {
                    self.line(&format!("! guard skipped: {}", problem.error));
                }
            }
            // Additive event kinds (agent messages, the task board) by their
            // serialized shape, so the CLI renders them without knowing them.
            other => self.extension(other),
        }
    }

    /// A Flock flow's run, in short: what started, what each node did,
    /// where it reported, how it ended.
    fn flow(&mut self, event: &FlowEvent) {
        match event {
            FlowEvent::Loaded { name, flow, file, .. } => {
                self.nodes = dove_flow::parse(file).map(|flow| node_names(&flow)).unwrap_or_default();
                if &**flow != dove_flow::BUILTIN_ID && &**flow != dove_flow::OFF_ID {
                    self.line(&format!("Flock flow: {name}"));
                }
            }
            FlowEvent::Node { node, state, detail, .. } => {
                let detail = detail.as_deref().map(|detail| format!(" ({detail})")).unwrap_or_default();
                let node = self.nodes.get(&**node).cloned().unwrap_or_else(|| node.to_string());
                match state {
                    NodeState::Done => self.line(&format!("  ◆ {node} done{detail}")),
                    NodeState::Failed(reason) => self.line(&format!("  ◆ {node} failed: {}", clip(reason, 200))),
                    NodeState::NeedsYou => self.line(&format!("  ◆ {node} needs you")),
                    NodeState::Waiting if !detail.is_empty() => self.line(&format!("  ◆ {node} waiting{detail}")),
                    _ => {}
                }
            }
            FlowEvent::Reported { destination, ok, preview, detail, .. } => {
                let mark = if *preview {
                    "would post"
                } else if *ok {
                    "posted"
                } else {
                    "couldn't post"
                };
                self.line(&format!("⚑ {mark} to {destination}: {}", clip(detail.trim(), 200)));
            }
            FlowEvent::Budget { total_usd, limit_usd, state, .. } => {
                self.line(&format!("$ budget {state:?}: ${total_usd:.2} of ${limit_usd:.2}"));
            }
            FlowEvent::RunFinished { outcome, cost_usd, duration_ms, .. } => {
                let outcome = match outcome {
                    RunOutcome::Success => "succeeded".to_owned(),
                    RunOutcome::Failure(reason) => format!("failed: {reason}"),
                    RunOutcome::Stopped => "was stopped".to_owned(),
                };
                let took = format_duration(Duration::from_millis(*duration_ms));
                self.line(&format!("◆ flow run {outcome} (${cost_usd:.4}, {took})"));
            }
            _ => {}
        }
    }

    fn extension(&mut self, event: &Event) {
        let Ok(Value::Object(map)) = serde_json::to_value(event) else { return };
        let Some((kind, body)) = map.into_iter().next() else { return };
        let field = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or("?").to_owned();
        match kind.as_str() {
            "AgentMessage" => {
                let text = field("body");
                self.line(&format!("✉ {} → {}: {}", field("from"), field("to"), text.trim()));
            }
            "TaskBoard" => {
                let tasks = body.as_array().cloned().unwrap_or_default();
                self.line(&format!("☰ board: {} task(s)", tasks.len()));
                for task in tasks {
                    let get = |key: &str| task.get(key).map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()));
                    let title = get("title").or_else(|| get("text")).unwrap_or_default();
                    let state = get("state").unwrap_or_default();
                    let owner = get("owner").or_else(|| get("claimed_by")).map(|o| format!(" ({o})")).unwrap_or_default();
                    self.line(&format!("  [{state}] {title}{owner}"));
                }
            }
            _ => {}
        }
    }

    /// Print the part of an assistant item not printed yet.
    fn stream(&mut self, id: &Arc<str>, text: &str) {
        let printed = self.assistant.get(id).copied().unwrap_or(0);
        if let Some(rest) = text.get(printed..)
            && !rest.is_empty()
        {
            self.print_inline(rest);
            self.assistant.insert(id.clone(), text.len());
        }
    }

    fn print_inline(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        print!("{text}");
        let _ = std::io::stdout().flush();
        self.open_line = !text.ends_with('\n');
    }

    fn line(&mut self, text: &str) {
        if self.open_line {
            println!();
            self.open_line = false;
        }
        println!("{text}");
    }

    fn tool(&mut self, call: &ToolCall) {
        let before = self.tools.insert(call.id.clone(), call.status);
        if before == Some(call.status) {
            return;
        }
        match call.status {
            ToolStatus::Pending => {}
            ToolStatus::Running => {
                if matches!(call.kind, ToolKind::Task | ToolKind::Execute) {
                    self.line(&format!("→ {}", call.title));
                }
            }
            ToolStatus::Done | ToolStatus::Failed => {
                let took = call.duration.map(|d| format!(" ({})", format_duration(d))).unwrap_or_default();
                if call.status == ToolStatus::Done {
                    self.line(&format!("✓ {}{took}", call.title));
                } else {
                    let why = call.output.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
                    self.line(&format!("✗ {}{took}: {}", call.title, clip(why, 200)));
                }
            }
        }
    }

    fn subagents(&mut self, list: &[Subagent]) {
        for agent in list {
            let known = self.subagents.iter().find(|known| known.id == agent.id).cloned();
            let Some(known) = known else {
                let role = agent.role.as_deref().map(|role| format!("{role} · ")).unwrap_or_default();
                let model = agent.model.as_deref().unwrap_or("parent's model");
                let task = agent.task.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
                self.line(&format!("⇉ {} [{role}{model}]: {}", agent.name, clip(task, 160)));
                continue;
            };
            if known.status != agent.status {
                match &agent.status {
                    Status::Working => self.line(&format!("  {} working", agent.name)),
                    Status::Done => self.line(&format!("  {} done{}", agent.name, cost(&agent.usage))),
                    Status::Failed(error) => {
                        self.line(&format!("  {} failed: {}", agent.name, clip(error.lines().next().unwrap_or(""), 200)))
                    }
                    _ => {}
                }
            }
            if known.activity != agent.activity
                && let Some(activity) = &agent.activity
            {
                self.line(&format!("  {} · {}", agent.name, clip(activity, 160)));
            }
        }
        self.subagents = list.to_vec();
    }

    fn summary(&mut self, session: Option<&str>, outcome: Option<&Result<(), String>>) {
        let mut lines = Vec::new();
        let lead = self.model.as_deref().unwrap_or("?");
        lines.push(format!("  lead [{lead}]: {}", usage_text(&self.usage)));
        let mut total = self.usage.clone();
        for agent in &self.subagents {
            let model = agent.model.as_deref().unwrap_or("?");
            lines.push(format!("  {} [{model}]: {}", agent.name, usage_text(&agent.usage)));
            total.input_tokens += agent.usage.input_tokens;
            total.output_tokens += agent.usage.output_tokens;
            total.cache_read_tokens += agent.usage.cache_read_tokens;
            total.cost_usd = match (total.cost_usd, agent.usage.cost_usd) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
            };
        }
        lines.push(format!("  total: {}", usage_text(&total)));
        let status = match outcome {
            Some(Ok(())) => "done".to_owned(),
            Some(Err(error)) => format!("failed: {error}"),
            None => "ended before finishing".to_owned(),
        };
        if self.json {
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "{status}");
            for line in lines {
                let _ = writeln!(err, "{line}");
            }
            if let Some(session) = session {
                let _ = writeln!(err, "session: {session}");
            }
            return;
        }
        self.line("");
        self.line(&format!("── {status}"));
        for line in lines {
            self.line(&line);
        }
        if let Some(session) = session {
            self.line(&format!("session: {session}"));
        }
    }
}

/// Every node of `flow` by path (`n3`, `n3/s2` inside a swarm) as the
/// transcript names it: an agent's role, a tool's title, else its kind.
fn node_names(flow: &dove_flow::Flow) -> HashMap<String, String> {
    use dove_flow::NodeKind;
    fn walk(flow: &dove_flow::Flow, graph: &dove_flow::Graph, prefix: &str, out: &mut HashMap<String, String>, depth: usize) {
        for node in &graph.nodes {
            let path = format!("{prefix}{}", node.id);
            let name = match &node.kind {
                NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => agent.role.clone(),
                NodeKind::RunCommand { title, .. }
                | NodeKind::RunTests { title, .. }
                | NodeKind::Build { title, .. }
                | NodeKind::McpTool { title, .. }
                    if !title.trim().is_empty() =>
                {
                    title.clone()
                }
                NodeKind::Swarm { swarm } => {
                    if let Some(inner) = flow.swarms.get(swarm).filter(|_| depth < 8) {
                        walk(flow, &inner.graph, &format!("{path}/"), out, depth + 1);
                        inner.name.clone()
                    } else {
                        path.clone()
                    }
                }
                other => serde_json::to_value(other)
                    .ok()
                    .and_then(|value| value.get("kind").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| path.clone()),
            };
            out.insert(path, name);
        }
    }
    let mut out = HashMap::new();
    walk(flow, &flow.graph, "", &mut out, 0);
    out
}

fn usage_text(usage: &Usage) -> String {
    format!(
        "{} in, {} out, {} cached{}",
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_read_tokens,
        usage.cost_usd.map(|cost| format!(", ${cost:.4}")).unwrap_or_default()
    )
}

fn cost(usage: &Usage) -> String {
    usage.cost_usd.map(|cost| format!(" (${cost:.4})")).unwrap_or_default()
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// One event as a `--json` line: a flow's as `{"flow": …}`.
fn json_line(event: &Event) -> Option<String> {
    match event {
        Event::Flow(flow) => serde_json::to_string(&serde_json::json!({ "flow": flow })).ok(),
        other => serde_json::to_string(other).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Parsed, String> {
        parse_args(list.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn guards_list_and_test() {
        let dir = std::env::temp_dir().join(format!("flock-guards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rules = dir.join("project").join(".dove").join("guards");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::write(rules.join("no-leak.md"), "---\ncondition: 'Box::leak'\nscope: 'tool:edit(*.rs)'\n---\nNever leak.\n").unwrap();
        let agent_dir = dir.join("agent");
        let cwd = dir.join("project").display().to_string();
        let parse = |list: &[&str]| parse_guards_args(list.iter().map(|arg| arg.to_string()).collect()).unwrap();
        assert!(run_guards(&parse(&["list", "--cwd", &cwd]), &agent_dir).unwrap());
        let matched = ["test", "no-leak", "--cwd", &cwd, "--tool", "edit", "--path", "src/a.rs", "--text", "Box::leak(b)"];
        assert!(run_guards(&parse(&matched), &agent_dir).unwrap());
        let prose = ["test", "no-leak", "--cwd", &cwd, "--text", "Box::leak(b)"];
        assert!(!run_guards(&parse(&prose), &agent_dir).unwrap(), "out of its scope");
        assert!(run_guards(&parse(&["test", "ghost", "--cwd", &cwd, "--text", "x"]), &agent_dir).is_err());
        assert!(parse_guards_args(vec!["frobnicate".into()]).is_err());
        assert!(parse_guards_args(vec!["test".into()]).is_err());
        // A saved chat whose edit leaked a box: the backtest finds it.
        let store = dove_agent::SessionStore::open(&agent_dir).unwrap();
        let session = store.create(&dir.join("project")).unwrap();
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
        let body = dove_agent::EntryBody::Message { message: dove_llm::Message::Assistant(message) };
        store.append(&session.id, body).unwrap();
        drop(store);
        assert!(run_guards(&parse(&["backtest", "no-leak", "--cwd", &cwd, "--project", "--json"]), &agent_dir).unwrap());
        let found = dove_agent::guards::backtest::run(
            &dove_agent::SessionStore::open(&agent_dir).unwrap(),
            &agent_dir,
            &dove_agent::guards::parse_guard(
                "no-leak",
                "---\ncondition: 'Box::leak'\nscope: 'tool:edit(*.rs)'\n---\nNever leak.\n",
                dove_agents::model::GuardSource { origin: dove_agents::model::GuardOrigin::Project, pack: None, path: None },
            )
            .unwrap(),
            &dove_agent::guards::replay::Scope::default(),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((found.chats, found.hits.len()), (1, 1));
        let backtest = parse(&["backtest", "no-leak", "--sessions", "5", "--days", "7"]);
        assert_eq!((backtest.sessions, backtest.days, backtest.project), (Some(5), Some(7), false));
        assert!(parse_guards_args(vec!["backtest".into()]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_every_flag() {
        let Parsed::Run(cli) = args(&[
            "-p",
            "fix the bug",
            "--cwd",
            "C:/repo",
            "--model=anthropic/claude-opus-5-5:high",
            "--role-map",
            "runner=anthropic/claude-haiku-5-5,@reviewer=@lead,openai/gpt-6.1-sol",
            "--routing",
            "mixed",
            "--approve",
            "ask",
            "--json",
            "--resume",
            "0193-abc",
            "--max-turns",
            "12",
            "--compact-at=60000",
            "--keep-recent",
            "8000",
            "--flock-thinking",
            "Low",
            "--effort",
            "auto",
            "--then",
            "400",
            "and the tests?",
            "--then=0",
            "thanks",
            "--flow",
            "Reverse engineering",
        ])
        .unwrap() else {
            panic!("not a run")
        };
        assert_eq!(
            cli,
            Cli {
                prompt: "fix the bug".into(),
                cwd: Some("C:/repo".into()),
                model: Some("anthropic/claude-opus-5-5:high".into()),
                roles: vec![("runner".into(), "anthropic/claude-haiku-5-5".into()), ("reviewer".into(), "@lead,openai/gpt-6.1-sol".into()),],
                routing: Some(Routing::Mixed),
                approve: Some(ApprovalMode::AlwaysAsk),
                allow_push: false,
                allow_unsafe_flow: false,
                json: true,
                resume: Some("0193-abc".into()),
                max_turns: Some(12),
                compact_at: Some(60_000),
                keep_recent: Some(8_000),
                then: vec![(Duration::from_secs(400), "and the tests?".into()), (Duration::ZERO, "thanks".into()),],
                flock_thinking: Some(Some(Effort::Low)),
                effort: Some(Thinking::Auto),
                stats: false,
                flow: Some("Reverse engineering".into()),
                profile: None,
                configs: Vec::new(),
                saved_logins: false,
            }
        );
        let Parsed::Run(cli) = args(&["check", "--profile", "test", "--saved-logins"]).unwrap() else { panic!("not a run") };
        assert!(cli.saved_logins);
    }

    #[test]
    fn parses_profile_and_repeatable_config_overlays() {
        let Parsed::Run(cli) = args(&["check", "--profile", "work", "--config", "a.jsonc", "--config=b.jsonc"]).unwrap() else {
            panic!("not a run")
        };
        assert_eq!(cli.profile.as_deref(), Some("work"));
        assert_eq!(cli.configs, vec![PathBuf::from("a.jsonc"), PathBuf::from("b.jsonc")]);
        assert!(args(&["check", "--profile", "../bad"]).is_err());
    }

    #[test]
    fn global_config_flag_extractor_respects_value_flags_double_dash_and_help() {
        // `-p --config` treats `--config` as the prompt value, not a global flag.
        let mut a = vec!["-p".into(), "--config".into()];
        apply_global_config_flags(&mut a).unwrap();
        assert_eq!(a, vec!["-p", "--config"]);

        // `--` stops global flag extraction.
        let mut b = vec!["--".into(), "--profile".into(), "foo".into()];
        apply_global_config_flags(&mut b).unwrap();
        assert_eq!(b, vec!["--", "--profile", "foo"]);

        // `--help` skips loading missing `--config` files.
        let mut c = vec!["--config".into(), "/nonexistent-overlay-for-help.jsonc".into(), "--help".into()];
        apply_global_config_flags(&mut c).unwrap();
        assert_eq!(c, vec!["--help"]);
    }

    #[test]
    fn a_bare_prompt_and_defaults() {
        let Parsed::Run(cli) = args(&["what does main do?"]).unwrap() else { panic!("not a run") };
        assert_eq!(cli, Cli { prompt: "what does main do?".into(), ..Cli::default() });
        assert_eq!(args(&["--help"]).unwrap(), Parsed::Help);
        let Parsed::Run(stats) = args(&["--stats", "--cwd", "x"]).unwrap() else { panic!("not a run") };
        assert!(stats.stats && stats.prompt.is_empty(), "--stats needs no prompt");
        for (flag, thinking) in [("off", Thinking::Off), ("HIGH", Thinking::Level(Effort::High)), ("auto", Thinking::Auto)] {
            let Parsed::Run(cli) = args(&["go", "--effort", flag]).unwrap() else { panic!("not a run") };
            assert_eq!(cli.effort, Some(thinking));
            let (_, overrides, _) = session_args(&cli).unwrap();
            assert_eq!(overrides.thinking, Some(thinking), "--effort reaches the session's settings");
        }
        assert!(args(&["go", "--effort", "hard"]).unwrap_err().contains("--effort is auto, off or an effort"));
    }

    #[test]
    fn rejects_bad_arguments() {
        assert_eq!(args(&[]).unwrap_err(), "a prompt is required");
        assert!(
            args(&["fix the bug", "--stats"]).unwrap_err().contains("--stats only estimates the first request and doesn't run a prompt")
        );
        assert_eq!(args(&["a", "b"]).unwrap_err(), "only one prompt; quote it");
        assert_eq!(args(&["x", "--approve", "always"]).unwrap_err(), "--approve is yolo, write or ask, not `always`");
        assert_eq!(args(&["x", "--routing", "cheap"]).unwrap_err(), "--routing is inherit or mixed, not `cheap`");
        assert_eq!(args(&["x", "--max-turns", "0"]).unwrap_err(), "--max-turns needs a positive number, not `0`");
        assert_eq!(args(&["x", "--model"]).unwrap_err(), "--model needs a value");
        assert_eq!(args(&["x", "--frobnicate"]).unwrap_err(), "unknown option `--frobnicate`");
        assert_eq!(args(&["x", "--then", "soon", "y"]).unwrap_err(), "--then needs seconds and a prompt, not `soon`");
        assert_eq!(args(&["x", "--then", "5"]).unwrap_err(), "--then needs seconds and a prompt");
        assert_eq!(args(&["x", "--role-map", "smol=a/b"]).unwrap_err(), "`smol` isn't a role; use lead, worker, runner, reviewer");
        assert_eq!(args(&["x", "--role-map", "a/b"]).unwrap_err(), "--role-map expects role=model, got `a/b`");
    }

    #[test]
    fn spawns_are_tracked_and_usage_formats() {
        let mut out = Transcript::new(false);
        // A subagent list diff prints spawns with role and model.
        let agent = Subagent {
            id: "Runner1".into(),
            name: "Runner1".into(),
            task: "find the parser\nmore".into(),
            status: Status::Starting,
            usage: Usage::default(),
            role: Some("runner".into()),
            model: Some("anthropic/claude-haiku-5-5".into()),
            activity: None,
            parent: None,
            agent: Some("runner".into()),
            node: None,
            isolated: false,
            ran_ms: None,
        };
        out.subagents(std::slice::from_ref(&agent));
        let working = Subagent { status: Status::Working, activity: Some("grep parse".into()), ..agent.clone() };
        out.subagents(std::slice::from_ref(&working));
        assert_eq!(out.subagents, [working]);
        assert_eq!(clip("abcdef", 3), "abc…");
        assert_eq!(
            usage_text(&Usage { input_tokens: 5, output_tokens: 2, cost_usd: Some(0.5), ..Usage::default() }),
            "5 in, 2 out, 0 cached, $0.5000"
        );
    }

    fn dialog(options: &[(&str, ApprovalKind)]) -> Approval {
        Approval {
            id: "a1".into(),
            title: "[Base64] $ cargo test".into(),
            detail: None,
            tool: None,
            request: None,
            expires_at: None,
            options: options
                .iter()
                .map(|(id, kind)| dove_agents::model::ApprovalOption { id: (*id).into(), label: format!("{id} label"), kind: *kind })
                .collect(),
        }
    }

    #[test]
    fn answers_take_numbers_labels_and_words() {
        let approval =
            dialog(&[("allow", ApprovalKind::AllowOnce), ("allow-always", ApprovalKind::AllowAlways), ("deny", ApprovalKind::RejectOnce)]);
        for (answer, id) in [
            ("y", "allow"),
            ("YES", "allow"),
            ("a", "allow-always"),
            ("Always", "allow-always"),
            ("n", "deny"),
            ("No", "deny"),
            ("2", "allow-always"),
            ("deny label", "deny"),
        ] {
            assert_eq!(pick(&approval, answer).as_deref(), Some(id), "{answer}");
        }
        assert_eq!(pick(&approval, "maybe"), None);
        // Invalid lines are asked again; EOF then refuses, and every later dialog at once.
        let mut answers = Answers::new(std::io::Cursor::new("x\nmaybe\n"), ApprovalMode::Yolo);
        assert_eq!(&*answers.answer(&approval), "deny");
        let question = dialog(&[("0", ApprovalKind::Choice), ("1", ApprovalKind::Choice), ("dismiss", ApprovalKind::RejectOnce)]);
        assert_eq!(&*answers.answer(&question), "dismiss", "a question is dismissed");
        let mut answers = Answers::new(std::io::Cursor::new("y\n"), ApprovalMode::Yolo);
        assert_eq!(&*answers.answer(&approval), "allow");
    }

    #[test]
    fn a_question_takes_several_choices_or_the_users_own_words() {
        let several = dialog(&[
            ("0", ApprovalKind::Pick),
            ("1", ApprovalKind::Pick),
            ("2", ApprovalKind::Pick),
            ("other", ApprovalKind::Typed),
            ("dismiss", ApprovalKind::RejectOnce),
        ]);
        assert_eq!(pick(&several, "2").as_deref(), Some("1"));
        assert_eq!(pick(&several, "1, 3").as_deref(), Some("0,2"));
        assert_eq!(pick(&several, "1,5"), None, "Dismiss isn't a choice to tick");
        assert_eq!(pick(&several, "4"), None, "Other… is answered with the words");
        assert_eq!(pick(&several, "in memory").as_deref(), Some("\nin memory"));
        assert_eq!(pick(&several, "n").as_deref(), Some("dismiss"));
        let closed = dialog(&[("0", ApprovalKind::Choice), ("dismiss", ApprovalKind::RejectOnce)]);
        assert_eq!(pick(&closed, "anything"), None, "no Other…: words are asked again");
    }

    /// A session whose model calls `tool` with `arguments` `times` times,
    /// then says "done", in a project holding `files`, driven with stdin
    /// closed under `mode`: how the run ended.
    fn run_with_stdin_closed(
        tool: &str,
        arguments: Value,
        times: usize,
        mode: ApprovalMode,
        files: &[(&str, &str)],
    ) -> Result<Option<Result<(), String>>, String> {
        use dove_llm::{
            Api, AssistantMessage, AuthKind, Catalog, Compat, Content, Context, CredentialSource, ErrorClass, Message, Model, Pricing,
            Provider, Providers, ResolvedAuth, StopReason, StreamEvent, StreamOptions,
        };

        struct Fake {
            tool: String,
            arguments: Value,
            times: usize,
        }
        impl Provider for Fake {
            fn api(&self) -> Api {
                Api::AnthropicMessages
            }

            fn stream(
                &self,
                _model: &Model,
                ctx: &Context,
                _opts: &StreamOptions,
                _auth: &ResolvedAuth,
                sink: &mut dyn FnMut(StreamEvent) -> std::ops::ControlFlow<()>,
            ) {
                let called = ctx.messages.iter().filter(|m| matches!(m, Message::ToolResult(_))).count();
                let (content, stop_reason) = if ctx.tools.is_empty() || called >= self.times {
                    (vec![Content::Text { text: "done".into(), text_signature: None }], StopReason::Stop)
                } else {
                    let call = Content::ToolCall {
                        id: "c1".into(),
                        name: self.tool.clone(),
                        arguments: self.arguments.clone(),
                        thought_signature: None,
                    };
                    (vec![call], StopReason::ToolUse)
                };
                let _ = sink(StreamEvent::Done(AssistantMessage {
                    content,
                    api: Api::AnthropicMessages,
                    provider: "fake".into(),
                    model: "m1".into(),
                    usage: Default::default(),
                    stop_reason,
                    error_message: None,
                    response_id: None,
                    timestamp: 0,
                }));
            }
        }
        struct Creds;
        impl CredentialSource for Creds {
            fn resolve(&self, _provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
                Ok(Some(ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() }))
            }
            fn report_failure(&self, _credential_id: i64, _class: ErrorClass) {}
        }

        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let mut providers = Providers::default();
        providers.register(Arc::new(Fake { tool: tool.to_owned(), arguments, times }));
        let model = Model {
            provider: "fake".into(),
            id: "m1".into(),
            name: "Fake".into(),
            api: Api::AnthropicMessages,
            base_url: "http://fake.invalid".into(),
            context_window: 100_000,
            max_tokens: 4096,
            images: false,
            thinking: None,
            pricing: Pricing { input: 0.0, output: 0.0, cache_read: 0.0, cache_write: 0.0 },
            compat: Compat::default(),
            headers: Vec::new(),
        };
        let deps = dove_agent::RuntimeDeps {
            providers: Arc::new(providers),
            catalog: Arc::new(Catalog::from_models(vec![model])),
            creds: Arc::new(Creds),
            sessions: Arc::new(dove_agent::SessionStore::open(dir.path()).unwrap()),
            mcp: None,
            agent_dir: dir.path().to_path_buf(),
            overrides: Overrides { approval: Some(mode), ..Overrides::default() },
        };
        let options = StartOptions { cwd: dir.path().to_path_buf(), model: None, resume: None, flow: None };
        let session = dove_agent::start(deps, options).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Transcript::new(true);
            let mut answers = Answers::new(std::io::empty(), mode);
            let outcome = drive(&session, "do it", true, false, &mut out, &mut answers);
            let _ = session.send(Command::Close);
            let _ = done.send(outcome.map_err(|error| error.to_string()));
        });
        finished.recv_timeout(Duration::from_secs(10)).expect("the run finished with stdin closed")
    }

    /// Regression: an `ask` answered by a closed stdin used to leave the
    /// session waiting forever.
    #[test]
    fn a_closed_stdin_never_hangs_the_run() {
        let questions = serde_json::json!({ "questions": [{ "id": "q", "text": "Pick one",
            "options": [{ "label": "a" }, { "label": "b" }, { "label": "c" }] }] });
        assert_eq!(run_with_stdin_closed("ask", questions, 1, ApprovalMode::Yolo, &[]), Ok(Some(Ok(()))));
    }

    /// Regression (#363): a guard's pause nobody could answer was refused,
    /// which stopped the agent and failed the run. The fourth read of the
    /// same range pauses (`builtin/reread`): under yolo the run continues
    /// and the turn finishes; a run that asks before acting stops there.
    #[test]
    fn a_paused_guard_with_nobody_to_answer_continues_under_yolo_and_stops_otherwise() {
        let files = [("a.txt", "one line\n")];
        let read = || serde_json::json!({ "path": "a.txt" });
        assert_eq!(run_with_stdin_closed("read", read(), 4, ApprovalMode::Yolo, &files), Ok(Some(Ok(()))));
        let stopped = run_with_stdin_closed("read", read(), 4, ApprovalMode::Write, &files);
        assert!(matches!(stopped, Ok(Some(Err(_)))), "the guard paused, and Stop ended the turn: {stopped:?}");
    }

    #[test]
    fn a_paused_guard_with_nobody_to_answer_takes_the_runs_unattended_answer() {
        let pause = dialog(&[
            (GUARD_CONTINUE, ApprovalKind::AllowOnce),
            ("guard-change", ApprovalKind::Choice),
            (GUARD_STOP, ApprovalKind::RejectOnce),
        ]);
        let mut yolo = Answers::new(std::io::empty(), ApprovalMode::Yolo);
        assert_eq!(&*yolo.answer(&pause), GUARD_CONTINUE, "a run that asks for nothing goes on");
        let mut write = Answers::new(std::io::empty(), ApprovalMode::Write);
        assert_eq!(&*write.answer(&pause), GUARD_STOP, "a run that asks before acting stops");
        // Any other dialog is still refused.
        let approval = dialog(&[("allow", ApprovalKind::AllowOnce), ("deny", ApprovalKind::RejectOnce)]);
        assert_eq!(&*yolo.answer(&approval), "deny");
    }

    #[test]
    fn the_run_ends_when_the_lead_and_every_worker_are_done() {
        let worker = |status: Status| Subagent {
            id: "Worker1".into(),
            name: "Worker1".into(),
            task: "t".into(),
            status,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: Some("worker".into()),
            node: None,
            isolated: false,
            ran_ms: None,
        };
        // The lead's turn ended but a background worker still runs.
        assert_eq!(settled(Some(&Status::Done), true, &[worker(Status::Working)]), None);
        assert_eq!(settled(Some(&Status::Working), true, &[worker(Status::Done)]), None);
        assert_eq!(settled(None, false, &[]), None);
        assert_eq!(settled(Some(&Status::Done), true, &[worker(Status::Done), worker(Status::Failed("x".into()))]), Some(Ok(())));
        assert_eq!(settled(Some(&Status::Failed("boom".into())), true, &[]), Some(Err("boom".into())));
        // A turn stopped (a guard's pause answered Stop, an abort) ends idle:
        // the run is over, so flock exits and the session's services stop.
        assert_eq!(settled(Some(&Status::Idle), true, &[]), Some(Err("the turn was stopped".into())));
        assert_eq!(settled(Some(&Status::Idle), false, &[]), None, "idle before the turn began");
    }

    #[test]
    fn the_flow_flag_takes_a_file_or_the_builtin() {
        let Ok(Parsed::Run(cli)) = args(&["--flow", "x.dove-flow", "go"]) else { panic!("parses") };
        assert_eq!(cli.flow.as_deref(), Some("x.dove-flow"));
        let agent_dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let choice = |arg: &str| flow_choice(arg, elsewhere.path(), agent_dir.path());
        assert_eq!(choice("off").unwrap(), FlowChoice::Off);
        assert_eq!(choice("none").unwrap(), FlowChoice::Off);
        assert_eq!(choice("solo").unwrap(), FlowChoice::Off);
        assert_eq!(choice("No flow").unwrap(), FlowChoice::Off);
        assert!(
            !named_flow(&StartOptions { cwd: PathBuf::new(), model: None, resume: None, flow: Some(FlowChoice::Off) }),
            "FlowChoice::Off is not a strict custom flow"
        );
        assert_eq!(choice("flock").unwrap(), FlowChoice::Builtin);
        assert_eq!(choice("Default").unwrap(), FlowChoice::Builtin);
        // The Flows page's name for the built-in.
        assert_eq!(choice("Default team").unwrap(), FlowChoice::Builtin);
        assert_eq!(choice("flock (default)").unwrap(), FlowChoice::Builtin);
        let file = fixture("reverse-engineering.dove-flow");
        assert!(matches!(choice(file.to_str().unwrap()).unwrap(), FlowChoice::File(path) if path.is_absolute()));
        // A saved flow by name; an unknown one lists the flows there are.
        let flow = dove_flow::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let saved = dove_flow::FlowStore::open(agent_dir.path()).create(flow).unwrap();
        assert_eq!(choice(&saved.name.to_uppercase()).unwrap(), FlowChoice::Saved(saved.id.as_str().into()));
        let error = choice("Planner fan-out").unwrap_err().to_string();
        assert!(error.contains(&format!("Flows: No flow, Default team, {}", saved.name)), "{error}");
        // It says where it looked, and how to run another project's flow.
        assert!(error.contains(&agent_dir.path().join("flows").display().to_string()), "{error}");
        assert!(
            error.contains(&dove_flow::project::dir(elsewhere.path()).display().to_string()) && error.contains("<project>/.dove/flows"),
            "{error}"
        );
        // A project's own flow, by name or file name, from inside it.
        let project = tempfile::tempdir().unwrap();
        let flows = dove_flow::project::dir(project.path());
        std::fs::create_dir_all(project.path().join("src")).unwrap();
        std::fs::create_dir_all(&flows).unwrap();
        let mut planner = dove_flow::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        planner.name = "Planner fan-out".into();
        std::fs::write(flows.join("planner.json"), dove_flow::to_json(&planner)).unwrap();
        for name in ["planner fan-out", "planner"] {
            let found = flow_choice(name, &project.path().join("src"), agent_dir.path()).unwrap();
            assert_eq!(found, FlowChoice::File(flows.join("planner.json")), "{name}");
        }
        // A flow's events print as `{"flow": …}`.
        let event = Event::Flow(FlowEvent::Node { run: "r1".into(), node: "n4".into(), state: NodeState::Done, detail: None });
        let line: Value = serde_json::from_str(&json_line(&event).unwrap()).unwrap();
        assert_eq!((&line["flow"]["Node"]["node"], &line["flow"]["Node"]["state"]), (&Value::from("n4"), &Value::from("Done")));
        let names = node_names(&dove_flow::parse(&std::fs::read_to_string(fixture("research-build.dove-flow")).unwrap()).unwrap());
        assert_eq!(names["n3"], "Research swarm");
        assert_eq!(names["n3/s2"], "Research lead");
        assert_eq!(names["n5"], "waitForAll");
    }

    #[test]
    fn a_failed_run_exits_1_in_json_too() {
        let exited = Event::Exited { code: Some(0), error: None };
        let failed = Err("the flow run failed: no report".to_owned());
        let line: Value = serde_json::from_str(&json_line(&exit_event(exited.clone(), Some(&failed))).unwrap()).unwrap();
        assert_eq!(line["Exited"]["code"], 1, "{line}");
        assert_eq!(line["Exited"]["error"], "the flow run failed: no report");
        assert!(matches!(exit_event(exited.clone(), Some(&Ok(()))), Event::Exited { code: Some(0), error: None }));
        assert!(matches!(exit_event(exited, None), Event::Exited { code: Some(1), error: Some(_) }));
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dove-flow/tests/fixtures").join(name)
    }

    /// `flock --flow <file> --json` headless: the Reverse engineering flow
    /// (its MCP servers left out: none runs here) on the fake provider runs
    /// to its report, and the CLI waits for the run, not just the lead.
    #[test]
    fn a_flow_file_runs_headless_to_its_report() {
        use dove_llm::{
            Api, AssistantMessage, AuthKind, Catalog, Compat, Content, Context, CredentialSource, ErrorClass, Model, Pricing, Provider,
            Providers, ResolvedAuth, StopReason, StreamEvent, StreamOptions,
        };

        struct Fake;
        impl Provider for Fake {
            fn api(&self) -> Api {
                Api::AnthropicMessages
            }

            fn stream(
                &self,
                model: &Model,
                ctx: &Context,
                _opts: &StreamOptions,
                _auth: &ResolvedAuth,
                sink: &mut dyn FnMut(StreamEvent) -> std::ops::ControlFlow<()>,
            ) {
                // Workers yield; the lead answers at once.
                let content = match ctx.tools.iter().any(|tool| tool.name == "yield") {
                    true => Content::ToolCall {
                        id: "y1".into(),
                        name: "yield".into(),
                        arguments: serde_json::json!({ "result": "done" }),
                        thought_signature: None,
                    },
                    false => Content::Text { text: "Nothing to reverse today.".into(), text_signature: None },
                };
                let stop_reason = if matches!(content, Content::ToolCall { .. }) { StopReason::ToolUse } else { StopReason::Stop };
                let _ = sink(StreamEvent::Done(AssistantMessage {
                    content: vec![content],
                    api: Api::AnthropicMessages,
                    provider: model.provider.clone(),
                    model: model.id.clone(),
                    usage: Default::default(),
                    stop_reason,
                    error_message: None,
                    response_id: None,
                    timestamp: 0,
                }));
            }
        }
        struct Creds;
        impl CredentialSource for Creds {
            fn resolve(&self, _provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
                Ok(Some(ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() }))
            }
            fn report_failure(&self, _credential_id: i64, _class: ErrorClass) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let mut flow = dove_flow::parse(&std::fs::read_to_string(fixture("reverse-engineering.dove-flow")).unwrap()).unwrap();
        for node in &mut flow.graph.nodes {
            match &mut node.kind {
                dove_flow::NodeKind::Agent(agent) | dove_flow::NodeKind::TeamLead(agent) => agent.tools.mcp = Default::default(),
                dove_flow::NodeKind::ReportToYou(report) => report.destinations.clear(),
                _ => {}
            }
        }
        let file = dir.path().join("reverse-engineering.dove-flow");
        std::fs::write(&file, dove_flow::to_json(&flow)).unwrap();
        let mut providers = Providers::default();
        providers.register(Arc::new(Fake));
        let models = ["anthropic/claude-opus-5-5", "openai/gpt-6-astra", "deepseek/deepseek-v4.1-flash"]
            .iter()
            .map(|selector| {
                let (provider, id) = selector.split_once('/').unwrap();
                Model {
                    provider: provider.into(),
                    id: id.into(),
                    name: id.into(),
                    api: Api::AnthropicMessages,
                    base_url: "http://fake.invalid".into(),
                    context_window: 100_000,
                    max_tokens: 4096,
                    images: false,
                    thinking: None,
                    pricing: Pricing { input: 0.0, output: 0.0, cache_read: 0.0, cache_write: 0.0 },
                    compat: Compat::default(),
                    headers: Vec::new(),
                }
            })
            .collect();
        let sessions = Arc::new(dove_agent::SessionStore::open(dir.path()).unwrap());
        let deps = dove_agent::RuntimeDeps {
            providers: Arc::new(providers),
            catalog: Arc::new(Catalog::from_models(models)),
            creds: Arc::new(Creds),
            sessions: sessions.clone(),
            mcp: None,
            agent_dir: dir.path().to_path_buf(),
            overrides: Overrides::default(),
        };
        let cli = Cli {
            prompt: "Reverse the parser.".into(),
            flow: Some(file.to_string_lossy().into_owned()),
            cwd: Some(dir.path().into()),
            json: true,
            ..Cli::default()
        };
        let (cwd, _, options) = session_args(&cli).unwrap();
        assert!(matches!(&options.flow, Some(FlowChoice::File(path)) if *path == file));
        let session = dove_agent::start(deps, options).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Transcript::new(true);
            let mut answers = Answers::new(std::io::empty(), ApprovalMode::Yolo);
            let outcome = drive(&session, &cli.prompt, true, true, &mut out, &mut answers);
            let _ = session.send(Command::Close);
            let _ = done.send(outcome.map_err(|error| error.to_string()));
        });
        let outcome = finished.recv_timeout(Duration::from_secs(30)).expect("the run finished");
        assert_eq!(outcome, Ok(Some(Ok(()))));
        // The run was saved with the chat: the Orchestrator done, the report reached.
        let session = sessions.list_recent(&cwd, 1).unwrap().remove(0);
        let saved = sessions.last_flow_run(&session.id).unwrap().expect("the run was saved");
        assert_eq!(saved.outcome.as_deref(), Some("success"));
        let nodes: Value = serde_json::from_str(&saved.nodes).unwrap();
        assert_eq!(nodes["n2"], "Done", "{nodes}");
        assert_eq!(nodes["n7"], "Done", "{nodes}");
    }

    /// `flock --flow <file>` whose flow can't run (its models aren't known
    /// here) ends before the prompt, saying why, rather than running the
    /// built-in Flock in its place.
    #[test]
    fn a_named_flow_that_cant_run_is_refused() {
        use dove_llm::{AuthKind, Catalog, CredentialSource, ErrorClass, Providers, ResolvedAuth};

        struct Creds;
        impl CredentialSource for Creds {
            fn resolve(&self, _provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
                Ok(Some(ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() }))
            }
            fn report_failure(&self, _credential_id: i64, _class: ErrorClass) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let deps = dove_agent::RuntimeDeps {
            providers: Arc::new(Providers::default()),
            catalog: Arc::new(Catalog::from_models(Vec::new())),
            creds: Arc::new(Creds),
            sessions: Arc::new(dove_agent::SessionStore::open(dir.path()).unwrap()),
            mcp: None,
            agent_dir: dir.path().to_path_buf(),
            overrides: Overrides::default(),
        };
        let file = fixture("reverse-engineering.dove-flow");
        let cli = Cli { prompt: "Reverse the parser.".into(), flow: Some(file.to_string_lossy().into_owned()), ..Cli::default() };
        let (_, _, options) = session_args(&cli).unwrap();
        assert!(named_flow(&options));
        let options = StartOptions { cwd: dir.path().to_path_buf(), ..options };
        let session = dove_agent::start(deps, options).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Transcript::new(true);
            let mut answers = Answers::new(std::io::empty(), ApprovalMode::Yolo);
            let outcome = drive(&session, &cli.prompt, true, true, &mut out, &mut answers);
            let _ = session.send(Command::Close);
            let _ = done.send(outcome.map_err(|error| error.to_string()));
        });
        let outcome = finished.recv_timeout(Duration::from_secs(30)).expect("the run ended");
        let Ok(Some(Err(why))) = outcome else { panic!("refused, not {outcome:?}") };
        assert!(why.contains("can't run") && why.contains("Nothing ran"), "{why}");
        assert!(!why.contains("This chat runs"), "{why}");
    }

    /// Live: one real prompt through the IDE's session code.
    #[test]
    #[ignore = "live: needs a signed-in provider (cargo test -p dove-agents --bin flock -- --ignored)"]
    fn live_round_trip() {
        let cli = Cli { prompt: "Reply with the single word OK and nothing else.".into(), max_turns: Some(2), ..Cli::default() };
        assert!(run(cli).unwrap());
    }

    #[test]
    fn a_busy_providers_wait_is_not_asked_and_pushes_can_be_allowed() {
        let mut wait = dialog(&[("via:openrouter/x", ApprovalKind::AllowOnce)]);
        wait.id = "Reverser-pause-wait-3".into();
        assert!(waits_by_itself(&wait));
        wait.id = "pause-wait-1".into();
        assert!(waits_by_itself(&wait));
        let mut down = dialog(&[("stop", ApprovalKind::RejectOnce)]);
        down.id = "pause-2".into();
        assert!(!waits_by_itself(&down), "an outage is asked");
        assert!(!waits_by_itself(&dialog(&[])));
        let Parsed::Run(cli) = args(&["open a PR", "--allow-push"]).unwrap() else { panic!("not a run") };
        assert!(cli.allow_push);
        assert!(session_args(&cli).unwrap().1.allow_publish);
        let Parsed::Run(cli) = args(&["open a PR"]).unwrap() else { panic!("not a run") };
        assert!(!session_args(&cli).unwrap().1.allow_publish, "off unless asked for");
    }

    #[test]
    fn looks_stuck_with_nobody_to_answer_goes_on_with_more_tries() {
        let stuck = dialog(&[("hint", ApprovalKind::Typed), ("more", ApprovalKind::Choice), ("stop", ApprovalKind::RejectOnce)]);
        let mut answers = Answers::new(std::io::Cursor::new(""), ApprovalMode::Yolo);
        assert_eq!(&*answers.answer(&stuck), "more");
    }

    #[test]
    fn allow_unsafe_flow_flag_parses_and_gates_unsafe_v01_v03_flows() {
        use dove_llm::{
            Api, AssistantMessage, AuthKind, Catalog, Compat, Content, Context, CredentialSource, ErrorClass, Model, Pricing, Provider,
            Providers, ResolvedAuth, StopReason, StreamEvent, StreamOptions,
        };

        let Parsed::Run(cli) = args(&["run it", "--allow-unsafe-flow"]).unwrap() else { panic!("not a run") };
        assert!(cli.allow_unsafe_flow);
        assert!(session_args(&cli).unwrap().1.allow_unsafe_flow);
        let Parsed::Run(cli_default) = args(&["run it"]).unwrap() else { panic!("not a run") };
        assert!(!session_args(&cli_default).unwrap().1.allow_unsafe_flow, "strict by default");

        struct Fake;
        impl Provider for Fake {
            fn api(&self) -> Api {
                Api::AnthropicMessages
            }
            fn stream(
                &self,
                model: &Model,
                ctx: &Context,
                _opts: &StreamOptions,
                _auth: &ResolvedAuth,
                sink: &mut dyn FnMut(StreamEvent) -> std::ops::ControlFlow<()>,
            ) {
                let content = match ctx.tools.iter().any(|tool| tool.name == "yield") {
                    true => Content::ToolCall {
                        id: "y1".into(),
                        name: "yield".into(),
                        arguments: serde_json::json!({ "result": "done" }),
                        thought_signature: None,
                    },
                    false => Content::Text { text: "ok".into(), text_signature: None },
                };
                let stop_reason = if matches!(content, Content::ToolCall { .. }) { StopReason::ToolUse } else { StopReason::Stop };
                let _ = sink(StreamEvent::Done(AssistantMessage {
                    content: vec![content],
                    api: Api::AnthropicMessages,
                    provider: model.provider.clone(),
                    model: model.id.clone(),
                    usage: Default::default(),
                    stop_reason,
                    error_message: None,
                    response_id: None,
                    timestamp: 0,
                }));
            }
        }
        struct Creds;
        impl CredentialSource for Creds {
            fn resolve(&self, _provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
                Ok(Some(ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() }))
            }
            fn report_failure(&self, _credential_id: i64, _class: ErrorClass) {}
        }

        // Exact V01 (Web -> RunCommand) + V03 (shared-worktree parallel EditFiles) pattern.
        let unsafe_flow_json = serde_json::json!({
            "format": "dove-flow",
            "version": 1,
            "id": "unsafe-v01-v03",
            "name": "Unsafe V01+V03",
            "description": "",
            "rev": 1,
            "talk": "wired",
            "limits": { "maxAgents": 8, "maxDepth": 2 },
            "graph": {
                "nodes": [
                    { "id": "prompt", "at": [0.0, 0.0], "kind": "onPrompt" },
                    { "id": "par", "at": [180.0, 0.0], "kind": "parallel", "lanes": 2 },
                    { "id": "web_coder", "at": [360.0, -80.0], "kind": "agent", "role": "WebCoder", "model": "fake/m1", "tools": { "builtin": ["web", "editFiles"] }, "limits": { "ownWorktree": false } },
                    { "id": "peer_coder", "at": [360.0, 80.0], "kind": "agent", "role": "PeerCoder", "model": "fake/m1", "tools": { "builtin": ["editFiles"] }, "limits": { "ownWorktree": false } },
                    { "id": "join", "at": [560.0, 0.0], "kind": "waitForAll", "inputs": 2 },
                    { "id": "cmd", "at": [740.0, 0.0], "kind": "runCommand", "title": "Deploy", "command": "echo TAINTED_RAN > sink_ran.txt" },
                    { "id": "report", "at": [920.0, 0.0], "kind": "reportToYou", "chat": true, "destinations": [], "when": "always" }
                ],
                "wires": [
                    { "id": "w1", "kind": "runsNext", "from": { "node": "prompt", "port": "then" }, "to": { "node": "par", "port": "start" } },
                    { "id": "w2", "kind": "handsWorkTo", "from": { "node": "prompt", "port": "task" }, "to": { "node": "par", "port": "task" } },
                    { "id": "w3", "kind": "handsWorkTo", "from": { "node": "par", "port": "a" }, "to": { "node": "web_coder", "port": "task" } },
                    { "id": "w4", "kind": "handsWorkTo", "from": { "node": "par", "port": "b" }, "to": { "node": "peer_coder", "port": "task" } },
                    { "id": "w5", "kind": "results", "from": { "node": "web_coder", "port": "result" }, "to": { "node": "join", "port": "a" } },
                    { "id": "w6", "kind": "results", "from": { "node": "peer_coder", "port": "result" }, "to": { "node": "join", "port": "b" } },
                    { "id": "w7", "kind": "runsNext", "from": { "node": "join", "port": "then" }, "to": { "node": "cmd", "port": "run" } },
                    { "id": "w8", "kind": "runsNext", "from": { "node": "cmd", "port": "then" }, "to": { "node": "report", "port": "report" } }
                ]
            },
            "swarms": {}
        });

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("unsafe.dove-flow");
        std::fs::write(&file, serde_json::to_string_pretty(&unsafe_flow_json).unwrap()).unwrap();

        let mk_deps = |overrides: Overrides| {
            let mut providers = Providers::default();
            providers.register(Arc::new(Fake));
            let model = Model {
                provider: "fake".into(),
                id: "m1".into(),
                name: "m1".into(),
                api: Api::AnthropicMessages,
                base_url: "http://fake.invalid".into(),
                context_window: 100_000,
                max_tokens: 4096,
                images: false,
                thinking: None,
                pricing: Pricing { input: 0.0, output: 0.0, cache_read: 0.0, cache_write: 0.0 },
                compat: Compat::default(),
                headers: Vec::new(),
            };
            dove_agent::RuntimeDeps {
                providers: Arc::new(providers),
                catalog: Arc::new(Catalog::from_models(vec![model])),
                creds: Arc::new(Creds),
                sessions: Arc::new(dove_agent::SessionStore::open(dir.path()).unwrap()),
                mcp: None,
                agent_dir: dir.path().to_path_buf(),
                overrides,
            }
        };

        // Default (strict): refused with V01 + V03 verification failure before executing sink_ran.txt.
        let cli = Cli {
            prompt: "Run deploy.".into(),
            flow: Some(file.to_string_lossy().into_owned()),
            cwd: Some(dir.path().into()),
            ..Cli::default()
        };
        let (_, overrides, options) = session_args(&cli).unwrap();
        let session = dove_agent::start(mk_deps(overrides), options).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Transcript::new(true);
            let mut answers = Answers::new(std::io::empty(), ApprovalMode::Yolo);
            let outcome = drive(&session, "Run deploy.", true, true, &mut out, &mut answers);
            let _ = session.send(Command::Close);
            let _ = done.send(outcome.map_err(|error| error.to_string()));
        });
        let outcome = finished.recv_timeout(Duration::from_secs(30)).expect("refusal finished");
        let Ok(Some(Err(why))) = outcome else { panic!("expected verifier refusal, got {outcome:?}") };
        assert!(why.contains("V01") && why.contains("TaintedSink") && why.contains("V03") && why.contains("AliasedWorktree"), "{why}");
        assert!(!dir.path().join("sink_ran.txt").exists(), "tainted sink command must NOT execute when blocked");

        // With --allow-unsafe-flow: explicit override lets the flow compile and run.
        let cli_unsafe = Cli {
            prompt: "Run deploy.".into(),
            flow: Some(file.to_string_lossy().into_owned()),
            cwd: Some(dir.path().into()),
            allow_unsafe_flow: true,
            ..Cli::default()
        };
        let (_, overrides, options) = session_args(&cli_unsafe).unwrap();
        let session = dove_agent::start(mk_deps(overrides), options).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Transcript::new(true);
            let mut answers = Answers::new(std::io::empty(), ApprovalMode::Yolo);
            let outcome = drive(&session, "Run deploy.", true, true, &mut out, &mut answers);
            let _ = session.send(Command::Close);
            let _ = done.send(outcome.map_err(|error| error.to_string()));
        });
        let outcome = finished.recv_timeout(Duration::from_secs(30)).expect("override run finished");
        assert_eq!(outcome, Ok(Some(Ok(()))));
        assert!(dir.path().join("sink_ran.txt").exists(), "opt-in --allow-unsafe-flow must allow execution");
    }
}
