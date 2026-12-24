//! Reproducible CLI harness for Flow IR (`FlowOp`), Formal Verifier (`verify_flow`),
//! and 2→60 teams scaling audits.

use std::{collections::BTreeMap, env, fs, path::Path, time::Instant};

use dove_flow::{
    FORMAT, Flow, FlowFile, VERSION,
    answer::{self, Known, KnownModel},
    default::default_flow,
    gallery, layout,
    model::{
        Builtin, CommitMessage, Condition, FlowId, FlowLimits, Graph, Node, NodeId, NodeKind, ReportNode, TalkMode, Wire, WireId, WireKind,
    },
    ops::{self, ConsultSpec, FlowOp, StepSpec},
    ports::{self, PortDir},
    templates,
    validate::{self, Severity},
    verify::{self, VerifyPolicy},
};

fn default_known() -> Known {
    Known {
        models: vec![
            KnownModel {
                selector: "venice/deepseek-v4-1-flash-1214".into(),
                name: "DeepSeek V4.1 Flash (1214)".into(),
                provider: "Venice".into(),
            },
            KnownModel { selector: "anthropic/claude-opus-4-6".into(), name: "Opus 4.6".into(), provider: "Anthropic".into() },
        ],
        roles: vec![
            ("lead".into(), "venice/deepseek-v4-1-flash-1214".into()),
            ("worker".into(), "venice/deepseek-v4-1-flash-1214".into()),
            ("runner".into(), "venice/deepseek-v4-1-flash-1214".into()),
            ("reviewer".into(), "venice/deepseek-v4-1-flash-1214".into()),
        ],
        servers: Some(Vec::new()),
    }
}

fn empty_flow(id: &str, name: &str) -> Flow {
    let mut flow = templates::template("blank").expect("blank template");
    flow.id = FlowId::new(id);
    flow.name = name.to_owned();
    flow.template = None;
    flow.limits = FlowLimits { budget: Some(2.50), max_agents: 8, ..FlowLimits::default() };
    flow.talk = TalkMode::Wired;
    flow.graph = Graph::default();
    flow.swarms = BTreeMap::new();
    flow
}

fn count_overlaps(flow: &Flow) -> usize {
    let mut overlaps = 0usize;
    for g in std::iter::once(&flow.graph).chain(flow.swarms.values().map(|s| &s.graph)) {
        for i in 0..g.nodes.len() {
            for j in (i + 1)..g.nodes.len() {
                let a = g.nodes[i].at;
                let b = g.nodes[j].at;
                if (a[0] - b[0]).abs() < 200.0 && (a[1] - b[1]).abs() < 90.0 {
                    overlaps += 1;
                }
            }
        }
    }
    overlaps
}

fn save_flow_file(flow: &Flow, path: &Path) -> Result<(), String> {
    let file = FlowFile { format: FORMAT.to_owned(), version: VERSION, flow: flow.clone() };
    let json = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

fn load_flow_file(path: &Path) -> Result<Flow, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    dove_flow::parse(&text).map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)] // CLI fixture builder with explicit role instructions per squad slot
fn build_4team_flow(
    name: &str,
    test_cmd: &str,
    architect_inst: &str,
    b1_role: &str,
    b1_inst: &str,
    b2_role: &str,
    b2_inst: &str,
    integrator_inst: &str,
) -> Result<Flow, String> {
    let mut flow = empty_flow(&name.to_lowercase().replace(' ', "-"), name);
    flow.graph.nodes.push(Node::new(NodeId::new("n1"), [0.0, 0.0], NodeKind::OnPrompt));

    let ops = vec![FlowOp::AddSquad {
        id: None,
        name: name.to_owned(),
        after: Some("n1".into()),
        wrap_in_swarm: false,
        architect: StepSpec::Agent {
            id: Some("architect".into()),
            role: "Architect".into(),
            purpose: "Design clean module boundaries, shared types/traits, and scaffold interfaces".into(),
            instructions: architect_inst.to_owned(),
            builtin: vec![Builtin::EditFiles, Builtin::Terminal],
            own_worktree: false,
            model: "@lead".into(),
            effort: None,
            copies: None,
            budget_per_task: Some(0.50),
            merge: None,
            mcp: Default::default(),
        },
        builders: vec![
            StepSpec::Agent {
                id: Some("builder_core".into()),
                role: b1_role.to_owned(),
                purpose: "Implement core simulation/domain engine and deterministic unit tests".into(),
                instructions: b1_inst.to_owned(),
                builtin: vec![Builtin::EditFiles, Builtin::Terminal],
                own_worktree: true,
                model: "@worker".into(),
                effort: None,
                copies: None,
                budget_per_task: Some(0.65),
                merge: None,
                mcp: Default::default(),
            },
            StepSpec::Agent {
                id: Some("builder_surface".into()),
                role: b2_role.to_owned(),
                purpose: "Implement presentation, rendering, HUD, input, and wiring against shared contract".into(),
                instructions: b2_inst.to_owned(),
                builtin: vec![Builtin::EditFiles, Builtin::Terminal],
                own_worktree: true,
                model: "@worker".into(),
                effort: None,
                copies: None,
                budget_per_task: Some(0.65),
                merge: None,
                mcp: Default::default(),
            },
        ],
        consults: vec![ConsultSpec {
            from: "builder_core".into(),
            to: "builder_surface".into(),
            purpose: "Share exact public API/contract signatures using [CONTRACT:topic] or [BLOCKER:topic] only — no acknowledgements"
                .into(),
            max: 3,
            both_ways: true,
        }],
        integrator: StepSpec::Agent {
            id: Some("integrator".into()),
            role: "Integrator".into(),
            purpose: "Wire modules together, resolve any compilation/test errors, verify all acceptance criteria".into(),
            instructions: integrator_inst.to_owned(),
            builtin: vec![Builtin::EditFiles, Builtin::Terminal],
            own_worktree: false,
            model: "@reviewer".into(),
            effort: None,
            copies: None,
            budget_per_task: Some(0.60),
            merge: None,
            mcp: Default::default(),
        },
        verify_gate: Some(StepSpec::RunTests {
            id: Some("tests".into()),
            title: "Run tests".into(),
            command: Some(test_cmd.to_owned()),
            filter: None,
        }),
        max_retries: 3,
        approval: None,
        report: true,
    }];

    let _ = ops::apply_ops(&mut flow, &ops)?;
    let errs: Vec<_> = validate::validate(&flow).into_iter().filter(|p| p.severity == Severity::Error).collect();
    if !errs.is_empty() {
        return Err(format!("validation errors: {errs:?}"));
    }
    let report = verify::verify_flow(&flow, VerifyPolicy::default());
    if !report.is_safe() {
        return Err(format!("formal verification failed: {:?}", report.violations));
    }
    Ok(flow)
}

fn raw_system_prompt(flow: &Flow, known: &Known) -> String {
    let mut kinds = String::new();
    let samples: Vec<(&str, NodeKind)> = vec![
        ("On prompt", NodeKind::OnPrompt),
        ("Agent", NodeKind::Agent(Default::default())),
        ("Team lead", NodeKind::TeamLead(Default::default())),
        ("Run tests", NodeKind::RunTests { title: "Run tests".into(), command: None, filter: None }),
        ("Build", NodeKind::Build { title: "Build".into(), check_only: false }),
        ("Run command", NodeKind::RunCommand { title: "Run command".into(), command: String::new(), timeout_secs: None }),
        ("Branch", NodeKind::Branch { condition: Condition::Passed }),
        ("Parallel", NodeKind::Parallel { lanes: 2 }),
        ("Wait for all", NodeKind::WaitForAll { inputs: 2 }),
        ("Ask me first", NodeKind::ask_me_first(String::new())),
        ("Open pull request", NodeKind::OpenPullRequest { title: String::new(), draft: true }),
        ("Commit", NodeKind::Commit { message: CommitMessage::Written, push: false }),
        ("Report to you", NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: Default::default() })),
    ];
    for (label, kind) in samples {
        let ps = ports::ports(&kind, &flow.swarms);
        let ins = ps.iter().filter(|p| p.dir == PortDir::In).map(|p| p.id.to_string()).collect::<Vec<_>>().join(", ");
        let outs = ps.iter().filter(|p| p.dir == PortDir::Out).map(|p| p.id.to_string()).collect::<Vec<_>>().join(", ");
        let node = Node::new(NodeId::new("n9"), [0., 0.], kind);
        kinds.push_str(&format!("- {label}: {}\n  pins in: {ins}; out: {outs}\n", serde_json::to_string(&node).unwrap_or_default()));
    }
    let builtins: Vec<String> = Builtin::ALL
        .iter()
        .map(|b| {
            format!("{} ({})", serde_json::to_value(b).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(), b.gives())
        })
        .collect();
    let wire = Wire::new(
        WireId::new("w1"),
        WireKind::RunsNext,
        dove_flow::PortRef { node: NodeId::new("n1"), port: dove_flow::PortId::new("then") },
        dove_flow::PortRef { node: NodeId::new("n2"), port: dove_flow::PortId::new("start") },
    );
    format!(
        "You edit Dove flows: graphs of nodes (agents, checks, commands, triggers) joined by wires, saved as JSON. \
Answer with one or two plain sentences naming nodes by their names, never by their ids, \
then the whole new flow as JSON in one ```json code block, nothing after it. Write it one line per node and wire; \
keep every node and wire you don't change as it is; place new nodes on a 40px grid left to right.\n\n\
Nodes:\n{kinds}\nBuiltins: {}\n\n{}\nA wire: {}\n",
        builtins.join(", "),
        known.describe(),
        serde_json::to_string(&wire).unwrap_or_default(),
    )
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    match cmd {
        "dump-4team-skate" => {
            let out = Path::new(args.get(2).expect("missing output path"));
            let flow = build_4team_flow(
                "4-Team Skate Squad",
                "cargo test",
                "You are the Architect of a 4-person Rust + Bevy engineering squad. \
Read Cargo.toml and existing files first. Design a clean, modular architecture with strict disjoint file ownership so your two parallel builders NEVER edit the same file: \
1) Create `src/contract.rs` defining ALL shared pure-Rust/Bevy types, resources, events, traits, and constants (TrackSpline, RailSegment, SkaterState, TrickKind, ComboState, InputFrame, GamePhase, LevelConfig) and wire `pub mod contract; pub mod sim; pub mod game;` in `src/lib.rs` (plus minimal stub modules `src/sim/mod.rs` and `src/game/mod.rs` so `cargo check` compiles immediately!). \
2) Run `cargo check` once to verify the contract compiles cleanly. \
3) Finish immediately after `cargo check` passes (do NOT call `task` or wait for builders — the Dove Flow runtime automatically spawns CoreSim and VisualGame in parallel once you finish!). In your concise final report, state the exact contract API and file ownership: CoreSim owns ONLY `src/sim/**`; VisualGame owns ONLY `src/game/**` and `src/main.rs`.",
                "CoreSim",
                "You are Builder 1 (Core Simulation & Physics) in a 4-person Rust + Bevy squad. You work in an isolated git worktree. \
STRICT OWNERSHIP: Edit ONLY files under `src/sim/` (never touch `src/contract.rs`, `src/game/`, or `src/main.rs`). \
Implement the complete OlliOlli World-inspired deterministic simulation in `src/sim/`: \
- Procedural spline terrain & ramps + elevation/slope queries + gaps + grindable rails (`src/sim/track.rs`) \
- Skater momentum/pumping, ollie, kickflip/heelflip/shuvit/grab tricks, manual chaining, rail grinding with spark/balance, clean vs sketchy vs slam landings (`src/sim/physics.rs`) \
- Combo multiplier, trick staleness/variety bonus, score banking on clean landing, bail wipeout, level finish & star grading (`src/sim/scoring.rs`) \
- Comprehensive deterministic headless unit tests (`src/sim/tests.rs`) covering spline physics, rail grind attach/exit, trick combo banking, bail resets, and a full automated bot run completing the level. \
Run `cargo test --lib` before finishing. Only message VisualGame if you hit a real [BLOCKER:topic] or need to announce a [CONTRACT:topic]; never send acks.",
                "VisualGame",
                "You are Builder 2 (Bevy Rendering, Camera, HUD & Input) in a 4-person Rust + Bevy squad. You work in an isolated git worktree. \
STRICT OWNERSHIP: Edit ONLY files under `src/game/` and `src/main.rs` (never touch `src/contract.rs` or `src/sim/`). \
Build the colorful Radlandia/OlliOlli World-inspired Bevy 2D presentation layer consuming ONLY types from `crate::contract` (plus thin adapter hooks that Integrator will connect to `crate::sim`): \
- Procedural stylized sky gradient, layered parallax mountains/palms/clouds, spline track ribbon + colorful ramp lip highlights + glowing metallic rails (`src/game/render.rs`) \
- Expressive procedural skater rig (board tilt to slope, crouch/pump squash, flip spin rotation during tricks, grind sparks, landing dust particles, bail tumble) + smooth velocity-lookahead camera (`src/game/skater_visuals.rs`) \
- Crisp HUD (score, live combo chain banner, multiplier badge, speed bar, trick callout popups, control legend, Title / Playing / Finished / Bailed overlays + R quick-restart + Demo/Autopilot toggle) (`src/game/hud.rs`) \
- Clean Bevy plugin wiring (`src/game/mod.rs` and `src/main.rs`) supporting keyboard controls (Space/W ollie+pump, J/K/L or Arrow tricks, Shift/S manual/grab, R restart, Tab autopilot demo). \
Verify `cargo check` compiles cleanly before finishing. Only message CoreSim for genuine [CONTRACT:topic] or [BLOCKER:topic] updates; never send acks.",
                "You are the Integrator & QA Lead of the 4-person Rust + Bevy squad. \
CoreSim and VisualGame just finished in isolated worktrees and their patches were merged. \
1) Inspect `git status` and connect `src/game/` to `src/sim/` cleanly (fixed-timestep simulation step feeding Bevy visuals, input -> `InputFrame`, track mesh synced to `TrackSpline`, autopilot demo mode). \
2) Run `cargo test` and `cargo build` and fix every compiler error, warning, or failing test. \
3) Ensure headless smoke tests verify BOTH the simulation physics/scoring AND Bevy `App` plugin registration + stepping (`MinimalPlugins` / headless schedule tick) without panicking. \
4) Summarize what was built, verified commands, and test counts.",
            )
            .expect("4-team skate flow");
            save_flow_file(&flow, out).expect("save");
            println!(
                "Saved 4-team skate flow to {} ({} nodes, {} wires, {} overlaps)",
                out.display(),
                flow.graph.nodes.len(),
                flow.graph.wires.len(),
                count_overlaps(&flow)
            );
        }
        "dump-4team-micro" => {
            let out = Path::new(args.get(2).expect("missing output path"));
            let flow = build_4team_flow(
                "4-Team Rust Squad",
                "cargo test",
                "You are the Architect of a 4-person Rust squad. Read Cargo.toml and scaffold `src/types.rs` (shared types/traits/errors) and `src/lib.rs` with stub modules (`pub mod types; pub mod engine; pub mod format;`). Run `cargo check` once. Finish immediately once `cargo check` passes (do NOT call `task` — the Dove Flow runtime automatically spawns CoreEngine and FormatterCLI in parallel once you return!). State exact disjoint ownership: CoreEngine owns ONLY `src/engine.rs`; FormatterCLI owns ONLY `src/format.rs` and `src/main.rs`.",
                "CoreEngine",
                "You are Builder 1 (Core Engine) in an isolated worktree. Edit ONLY `src/engine.rs`. Implement the core logic + unit tests against `crate::types`. Run `cargo test --lib` before finishing. Only send [CONTRACT:topic] or [BLOCKER:topic] messages; never send acks.",
                "FormatterCLI",
                "You are Builder 2 (Formatter & CLI) in an isolated worktree. Edit ONLY `src/format.rs` and `src/main.rs`. Implement formatting/reporting + CLI parsing against `crate::types`. Verify `cargo check` compiles before finishing. Only send [CONTRACT:topic] or [BLOCKER:topic] messages; never send acks.",
                "You are the Integrator. Wire `src/engine.rs` and `src/format.rs` together cleanly, add integration tests in `tests/`, and run `cargo test` until 100% green with zero warnings.",
            )
            .expect("4-team micro flow");
            save_flow_file(&flow, out).expect("save");
            println!(
                "Saved 4-team micro flow to {} ({} nodes, {} wires, {} overlaps)",
                out.display(),
                flow.graph.nodes.len(),
                flow.graph.wires.len(),
                count_overlaps(&flow)
            );
        }
        "audit-templates" => {
            let mut flows: Vec<(String, Flow)> = Vec::new();
            flows.push(("default_flow".into(), default_flow(&[], true)));
            for t in templates::TEMPLATES {
                if let Some(f) = templates::template(t.id) {
                    flows.push((format!("template:{}", t.id), f));
                }
            }
            for g in gallery::GALLERY {
                if let Some(f) = gallery::gallery(g.id) {
                    flows.push((format!("gallery:{}", g.id), f));
                }
            }
            let mut results = Vec::new();
            for (name, flow) in flows {
                let t0 = Instant::now();
                let val_errs = validate::validate(&flow).into_iter().filter(|p| p.severity == Severity::Error).count();
                let report = verify::verify_flow(&flow, VerifyPolicy::default());
                let elapsed_us = t0.elapsed().as_micros();
                let repairs = verify::repair_ops(&flow, &report).len();
                let violations: Vec<serde_json::Value> = report
                    .violations
                    .iter()
                    .map(|v| {
                        serde_json::json!({
                            "rule": v.code(),
                            "message": v.to_string(),
                            "witness": v.witness_path().iter().map(|n| n.as_str()).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                results.push(serde_json::json!({
                    "name": name,
                    "nodes": flow.graph.nodes.len(),
                    "swarms": flow.swarms.len(),
                    "validate_errors": val_errs,
                    "safe": report.is_safe(),
                    "violation_count": report.violations.len(),
                    "violations": violations,
                    "deterministic_repairs": repairs,
                    "verify_us": elapsed_us,
                }));
            }
            println!("{}", serde_json::to_string_pretty(&results).unwrap());
        }
        "dump-ops-system" => {
            println!("{}", ops::ops_system_prompt(&default_known()));
        }
        "dump-raw-system" => {
            let flow = load_flow_file(Path::new(&args[2])).expect("load flow");
            println!("{}", raw_system_prompt(&flow, &default_known()));
        }
        "dump-semantic" => {
            let flow = load_flow_file(Path::new(&args[2])).expect("load flow");
            println!("{}", answer::compact_semantic(&flow));
        }
        "dump-compact" => {
            let flow = load_flow_file(Path::new(&args[2])).expect("load flow");
            println!("{}", answer::compact(&flow));
        }
        "eval-raw" => {
            let before = load_flow_file(Path::new(&args[2])).expect("before flow");
            let reply = fs::read_to_string(&args[3]).expect("reply text");
            let t0 = Instant::now();
            let ans = answer::read(&reply, false, &before, &default_known());
            let mut val_errors = Vec::new();
            let mut violations = Vec::new();
            let mut overlaps = 0usize;
            let mut node_count = 0usize;
            let mut moved_untouched = 0usize;
            if let Some(after) = &ans.flow {
                node_count = after.graph.nodes.len() + after.swarms.values().map(|s| s.graph.nodes.len()).sum::<usize>();
                val_errors = validate::validate(after)
                    .into_iter()
                    .filter(|p| p.severity == Severity::Error)
                    .map(|p| format!("[{}] {}", p.code, p.message))
                    .collect();
                let vr = verify::verify_flow(after, VerifyPolicy::default());
                violations = vr.violations.iter().map(|v| format!("[{}] {v}", v.code())).collect();
                overlaps = count_overlaps(after);
                for bn in &before.graph.nodes {
                    if let Some(an) = after.graph.node(&bn.id)
                        && ((an.at[0] - bn.at[0]).abs() > 1.0 || (an.at[1] - bn.at[1]).abs() > 1.0)
                    {
                        moved_untouched += 1;
                    }
                }
            }
            let out = serde_json::json!({
                "mode": "raw_json",
                "parsed": ans.flow.is_some(),
                "faults": ans.faults.iter().map(|f| f.detail.clone()).collect::<Vec<_>>(),
                "validate_errors": val_errors,
                "valid_1shot": ans.flow.is_some() && ans.faults.is_empty() && val_errors.is_empty(),
                "verify_safe": ans.flow.is_some() && violations.is_empty(),
                "verify_violations": violations,
                "node_count": node_count,
                "overlaps": overlaps,
                "moved_untouched": moved_untouched,
                "eval_us": t0.elapsed().as_micros(),
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
        }
        "eval-ops" => {
            let before = load_flow_file(Path::new(&args[2])).expect("before flow");
            let reply = fs::read_to_string(&args[3]).expect("reply text");
            let t0 = Instant::now();
            let mut candidate = before.clone();
            let mut parse_err: Option<String> = None;
            let mut lower_err: Option<String> = None;
            let mut op_count = 0usize;
            let mut parsed = false;
            match ops::parse_ops_response(&reply) {
                Ok((_, ops_list)) => {
                    op_count = ops_list.len();
                    if ops_list.is_empty() {
                        parse_err = Some("zero ops parsed".into());
                    } else {
                        match ops::apply_ops_incremental(&mut candidate, &ops_list) {
                            Ok(_) => parsed = true,
                            Err(e) => lower_err = Some(e),
                        }
                    }
                }
                Err(e) => parse_err = Some(e),
            }
            let mut val_errors = Vec::new();
            let mut violations = Vec::new();
            let mut repairs = 0usize;
            let mut repaired_safe = false;
            let mut overlaps = 0usize;
            let mut node_count = 0usize;
            let mut moved_untouched = 0usize;
            if parsed {
                node_count = candidate.graph.nodes.len() + candidate.swarms.values().map(|s| s.graph.nodes.len()).sum::<usize>();
                val_errors = validate::validate(&candidate)
                    .into_iter()
                    .filter(|p| p.severity == Severity::Error)
                    .map(|p| format!("[{}] {}", p.code, p.message))
                    .collect();
                let vr = verify::verify_flow(&candidate, VerifyPolicy::default());
                violations = vr.violations.iter().map(|v| format!("[{}] {v}", v.code())).collect();
                if !vr.is_safe() {
                    let fix = verify::repair_ops(&candidate, &vr);
                    repairs = fix.len();
                    if !fix.is_empty() {
                        let mut fixed = candidate.clone();
                        if ops::apply_ops_incremental(&mut fixed, &fix).is_ok() {
                            repaired_safe = verify::verify_flow(&fixed, VerifyPolicy::default()).is_safe();
                        }
                    }
                }
                overlaps = count_overlaps(&candidate);
                for bn in &before.graph.nodes {
                    if let Some(an) = candidate.graph.node(&bn.id)
                        && ((an.at[0] - bn.at[0]).abs() > 1.0 || (an.at[1] - bn.at[1]).abs() > 1.0)
                    {
                        moved_untouched += 1;
                    }
                }
                let _ = layout::auto_layout;
            }
            let out = serde_json::json!({
                "mode": "flow_ops",
                "parsed": parsed,
                "op_count": op_count,
                "parse_error": parse_err,
                "lower_error": lower_err,
                "validate_errors": val_errors,
                "valid_1shot": parsed && val_errors.is_empty(),
                "verify_safe": parsed && violations.is_empty(),
                "verify_violations": violations,
                "deterministic_repairs": repairs,
                "repaired_safe": repaired_safe,
                "node_count": node_count,
                "overlaps": overlaps,
                "moved_untouched": moved_untouched,
                "eval_us": t0.elapsed().as_micros(),
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
        }
        _ => {
            eprintln!("Unknown command `{cmd}`");
            std::process::exit(2);
        }
    }
}
