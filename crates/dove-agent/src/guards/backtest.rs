//! Backtest: a guard replayed over saved chats, without calling any model.
//! A pattern guard reads the stored replies, thinking and tool arguments as
//! if they streamed; a behaviour guard watches the stored calls and their
//! results. Both go through the session engine itself ([`Guards`]), so a
//! hit is exactly what the guard would have done then: its rung on the
//! ladder, its message. A judge guard's hits are the calls its judge would
//! have been asked about.
//!
//! What a hit would have saved is estimated from what followed it: a pause
//! saves the rest of the loop it stopped (the turn's steps up to the next
//! file change), a nudge on a repeated failure or call saves the retries
//! that repeated it again, a rewind saves the call and the step undoing it.
//! No step is counted twice.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dove_agent_model::{Detector, Diff, GuardAnswer, GuardFiring, GuardId, GuardKind, GuardResponse, GuardTrigger};
use dove_llm::Json;

use super::{
    Guard,
    behaviour::{Planned, Ran, call_paths, describe, writes},
    engine::{Act, GuardBook, Guards},
    matcher::Compiled,
    replay::{self, Block, Scope, Step, Transcript},
};
use crate::session::SessionStore;

/// Characters of a context line.
const LINE_CHARS: usize = 220;

/// What a backtest found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Backtest {
    pub guard: GuardId,
    /// Chats read (a chat's Flock workers are part of it).
    pub chats: usize,
    /// Agent steps replayed.
    pub steps: usize,
    pub hits: Vec<BacktestHit>,
    pub tokens_saved: u64,
    pub usd_saved: f64,
    /// Stopped before it read everything.
    pub cancelled: bool,
}

impl Backtest {
    /// The chats it would have fired in.
    pub fn chats_hit(&self) -> usize {
        self.hits.iter().map(|hit| &hit.session).collect::<HashSet<_>>().len()
    }
}

/// One place the guard would have fired.
#[derive(Clone, Debug, PartialEq)]
pub struct BacktestHit {
    /// Stable across runs (its helpful / false-alarm mark is kept by it).
    pub id: String,
    pub session: Arc<str>,
    pub title: Option<String>,
    /// The Flock worker (`None`: the chat's own agent).
    pub agent: Option<String>,
    /// The turn and its step (0-based), and the step's entry.
    pub turn: usize,
    pub step: usize,
    pub entry: Arc<str>,
    /// Unix ms.
    pub at: i64,
    /// What it would have done; `None`: its judge would have been asked.
    pub response: Option<GuardResponse>,
    /// The chip line ("same failing command ×3", "matched in `bash`").
    pub summary: String,
    /// What it matched or saw.
    pub excerpt: String,
    /// The steps around it.
    pub context: Vec<ContextLine>,
    pub tokens_saved: u64,
    pub usd_saved: f64,
    /// The user's mark: helpful (`true`) or a false alarm.
    pub verdict: Option<bool>,
}

/// One line of a hit's context.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextLine {
    pub kind: ContextKind,
    pub text: String,
    /// Of the step the guard fired on.
    pub hit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextKind {
    User,
    Text,
    Thinking,
    Call,
    Result,
    Error,
}

/// A sighting a step saw: its detector, key and detail.
type Seen = (Detector, String, String);

struct Raw {
    turn: usize,
    step: usize,
    response: Option<GuardResponse>,
    summary: String,
    excerpt: String,
    /// A behaviour firing: what it saw, to find its repeats.
    sighting: Option<(Detector, String)>,
}

/// Backtest `guard` over the chats `scope` names in `store`, with the
/// user's marks (from `agent_dir`'s `guards.db`) on the hits.
pub fn run(store: &SessionStore, agent_dir: &Path, guard: &Guard, scope: &Scope, cancel: &AtomicBool) -> anyhow::Result<Backtest> {
    let (transcripts, chats) = replay::load(store, scope, cancel)?;
    let mut result = backtest(guard, &transcripts, cancel).map_err(anyhow::Error::msg)?;
    result.chats = chats;
    let marks = super::stats::backtest_marks(agent_dir, &guard.id);
    for hit in &mut result.hits {
        hit.verdict = marks.get(&hit.id).copied();
    }
    Ok(result)
}

/// Backtest `guard` over `transcripts` (each chat's agents). `chats`: the
/// distinct sessions among them.
pub fn backtest(guard: &Guard, transcripts: &[Transcript], cancel: &AtomicBool) -> Result<Backtest, String> {
    let compiled = Arc::new(Compiled::new(Guard { enabled: true, ..guard.clone() })?);
    let mut result = Backtest {
        guard: guard.id.clone(),
        chats: transcripts.iter().map(|transcript| &transcript.session).collect::<HashSet<_>>().len(),
        ..Backtest::default()
    };
    for transcript in transcripts {
        if cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            break;
        }
        result.steps += transcript.steps();
        for hit in replay_one(&compiled, transcript) {
            result.tokens_saved += hit.tokens_saved;
            result.usd_saved += hit.usd_saved;
            result.hits.push(hit);
        }
    }
    result.hits.sort_by_key(|hit| std::cmp::Reverse(hit.at));
    Ok(result)
}

/// The tools a chat's agent had: every tool it called that ran.
fn tools_of(transcript: &Transcript) -> Vec<String> {
    let mut tools: Vec<String> = Vec::new();
    for call in transcript.turns.iter().flat_map(|turn| &turn.steps).flat_map(Step::calls) {
        let unknown = call.result.as_ref().is_some_and(|result| result.is_error && result.output.contains("is not available"));
        if !unknown && !tools.contains(&call.name) {
            tools.push(call.name.clone());
        }
    }
    tools
}

/// The changes a successful call made, as well as history tells: a write's
/// content over what was written before; an edit's introduced text (its
/// replaced text when the call names it, else the file as last seen).
/// `files` follows each file's content so far.
fn diffs_of(name: &str, args: &Json, files: &mut HashMap<String, String>) -> Vec<Diff> {
    let mut diffs = Vec::new();
    let paths = call_paths(name, args);
    match name {
        "write" => {
            for entry in crate::tools::write::entries(args) {
                let path = entry.get("path").and_then(Json::as_str).map(str::trim).filter(|path| !path.is_empty());
                if let (Some(path), Some(content)) = (path, entry.get("content").and_then(Json::as_str)) {
                    let old = files.insert(path.to_owned(), content.to_owned());
                    diffs.push(Diff { path: PathBuf::from(path), old_text: old, new_text: content.to_owned() });
                }
            }
        }
        "edit" => {
            let replaced: HashMap<String, String> = crate::tools::edit::replaced_text(args).into_iter().collect();
            for (path, new) in crate::tools::edit::introduced_text(args) {
                let before = files.insert(path.clone(), new.clone());
                let old = replaced.get(&path).cloned().or(before).or_else(|| Some(String::new()));
                diffs.push(Diff { path: PathBuf::from(path), old_text: old, new_text: new });
            }
        }
        "delete" | "move" => {
            if let Some(path) = paths.first() {
                let old = files.remove(path).or_else(|| Some(String::new()));
                diffs.push(Diff { path: PathBuf::from(path), old_text: old, new_text: String::new() });
            }
        }
        _ => {}
    }
    diffs
}

fn note(seen: &mut Vec<Seen>, sightings: &[super::behaviour::Sighting]) {
    seen.extend(sightings.iter().map(|sighting| (sighting.detector, sighting.key.clone(), sighting.detail.clone())));
}

fn raw_of(turn: usize, step: usize, firing: &GuardFiring, seen: &[Seen]) -> Raw {
    let (excerpt, sighting) = match &firing.trigger {
        GuardTrigger::Pattern { excerpt, .. } => (excerpt.clone(), None),
        GuardTrigger::Behaviour { detector, detail, .. } => {
            let key = seen.iter().find(|(seen, _, shown)| seen == detector && shown == detail).map(|(_, key, _)| key.clone());
            (detail.clone(), key.map(|key| (*detector, key)))
        }
        GuardTrigger::Judge { verdict, .. } => (verdict.clone(), None),
    };
    Raw { turn, step, response: Some(firing.response), summary: firing.summary.clone(), excerpt, sighting }
}

/// One agent's conversation, replayed through the engine.
fn replay_one(compiled: &Arc<Compiled>, transcript: &Transcript) -> Vec<BacktestHit> {
    let book = GuardBook::of(vec![compiled.clone()]);
    let agent = transcript.agent.as_deref().map(Arc::from);
    let (mut guards, _) = Guards::new(&book, &[], transcript.roles.clone(), None, agent, PathBuf::new());
    let tools = tools_of(transcript);
    guards.set_tools(tools.clone());
    let base = Instant::now();
    let start = transcript.turns.iter().flat_map(|turn| &turn.steps).map(|step| step.at).min().unwrap_or_default();
    let mut files: HashMap<String, String> = HashMap::new();
    let mut seen: Vec<Vec<Vec<Seen>>> = Vec::new();
    let mut raws: Vec<Raw> = Vec::new();
    let nothing = |_: &str| None;
    for (ti, turn) in transcript.turns.iter().enumerate() {
        guards.new_turn();
        let mut turn_seen = Vec::new();
        for (si, step) in turn.steps.iter().enumerate() {
            let mut step_seen: Vec<Seen> = Vec::new();
            // What it wrote, as if it streamed.
            if let Some(mut scan) = guards.scan(&step.model) {
                for (bi, block) in step.blocks.iter().enumerate() {
                    let hit = match block {
                        Block::Text(text) => scan.text(bi, text, false),
                        Block::Thinking(text) => scan.text(bi, text, true),
                        Block::Call(call) => {
                            scan.tool_start(bi, &call.name);
                            scan.tool_delta(bi, &call.args.to_string())
                        }
                    };
                    if let Some(hit) = hit {
                        guards.on_hit(&scan, hit);
                    }
                }
                for hit in scan.finish() {
                    guards.on_hit(&scan, hit);
                }
            }
            // What it was about to do.
            let calls: Vec<(String, String, Json)> =
                step.calls().map(|call| (call.id.clone(), call.name.clone(), call.args.clone())).collect();
            let planned: Vec<Planned> = calls.iter().map(|(id, name, args)| Planned { id, name, args }).collect();
            let mut sightings = guards.behaviour.before(&planned, &tools, &transcript.cwd, &[], None);
            if calls.is_empty() {
                sightings.extend(guards.behaviour.text(&step.text(), &tools));
            } else {
                guards.calm(Detector::ToolCallAsText);
            }
            note(&mut step_seen, &sightings);
            guards.sightings(sightings);
            for ask in guards.judge_asks(&calls) {
                raws.push(Raw {
                    turn: ti,
                    step: si,
                    response: None,
                    summary: format!("its judge would check `{}`", ask.tool),
                    excerpt: describe(
                        &ask.tool,
                        &calls.iter().find(|(id, ..)| *id == ask.call).map(|(_, _, args)| args.clone()).unwrap_or_default(),
                    ),
                    sighting: None,
                });
            }
            match guards.decide(true, &nothing) {
                Act::Go => {}
                Act::Rewind { firings, .. } => {
                    if let Some(firing) = firings.first() {
                        raws.push(raw_of(ti, si, firing, &step_seen));
                    }
                }
                Act::Pause { firing, sighting } => {
                    raws.push(raw_of(ti, si, &firing, &step_seen));
                    // History went on: as if the user let it.
                    guards.answered(&firing, sighting.as_ref(), &GuardAnswer::Continue);
                }
            }
            // What it spent, and what its calls did.
            let now = base + Duration::from_millis((step.at - start).max(0) as u64);
            let writes_files = step.calls().any(|call| writes(&call.name));
            let sightings = guards.behaviour.spent(now, step.cost_usd, step.output, writes_files, None);
            note(&mut step_seen, &sightings);
            guards.sightings(sightings);
            let diffs: Vec<Vec<Diff>> = step
                .calls()
                .map(|call| match &call.result {
                    Some(result) if !result.is_error => diffs_of(&call.name, &call.args, &mut files),
                    _ => Vec::new(),
                })
                .collect();
            let ran: Vec<Ran> = step
                .calls()
                .zip(&diffs)
                .filter_map(|(call, diffs)| {
                    let result = call.result.as_ref()?;
                    Some(Ran {
                        id: &call.id,
                        name: &call.name,
                        args: &call.args,
                        is_error: result.is_error,
                        output: &result.output,
                        diffs: diffs.iter().collect(),
                        // Chats from before `plan` kept a `todo` list.
                        plan: matches!(call.name.as_str(), "plan" | "todo") && !result.is_error,
                    })
                })
                .collect();
            if !calls.is_empty() {
                let sightings = guards.behaviour.after(&ran);
                note(&mut step_seen, &sightings);
                guards.sightings(sightings);
            }
            if let Act::Pause { firing, sighting } = guards.decide(false, &nothing) {
                raws.push(raw_of(ti, si, &firing, &step_seen));
                guards.answered(&firing, sighting.as_ref(), &GuardAnswer::Continue);
            }
            for (_, firing, _) in guards.take_nudges() {
                raws.push(raw_of(ti, si, &firing, &step_seen));
            }
            turn_seen.push(step_seen);
        }
        seen.push(turn_seen);
    }
    hits_of(transcript, raws, &seen, compiled.guard.kind)
}

/// Whether a step changed a file (the agent got somewhere).
fn progressed(step: &Step) -> bool {
    step.calls().any(|call| {
        matches!(call.name.as_str(), "edit" | "write" | "delete" | "move") && call.result.as_ref().is_some_and(|result| !result.is_error)
    })
}

/// The hits, with their savings and context.
fn hits_of(transcript: &Transcript, raws: Vec<Raw>, seen: &[Vec<Vec<Seen>>], kind: GuardKind) -> Vec<BacktestHit> {
    let mut counted: HashSet<(usize, usize)> = HashSet::new();
    let mut per_step: HashMap<(usize, usize), usize> = HashMap::new();
    let mut hits = Vec::with_capacity(raws.len());
    for raw in raws {
        let turn = &transcript.turns[raw.turn];
        let step = &turn.steps[raw.step];
        let mut later = |test: &dyn Fn(usize, &Step) -> Option<bool>| -> (u64, f64) {
            let (mut tokens, mut usd) = (0u64, 0f64);
            for (at, next) in turn.steps.iter().enumerate().skip(raw.step + 1) {
                match test(at, next) {
                    None => break,
                    Some(false) => continue,
                    Some(true) => {}
                }
                if counted.insert((raw.turn, at)) {
                    tokens += next.tokens;
                    usd += next.cost_usd;
                }
            }
            (tokens, usd)
        };
        let (tokens_saved, usd_saved) = match (raw.response, &raw.sighting) {
            // The rest of the loop it stopped, up to the next change.
            (Some(GuardResponse::Pause), _) => later(&|_, next| (!progressed(next)).then_some(true)),
            // The retries that repeated what it saw.
            (Some(GuardResponse::Nudge), Some((detector, key))) => {
                later(&|at, _| Some(seen[raw.turn].get(at).is_some_and(|step| step.iter().any(|(d, k, _)| d == detector && k == key))))
            }
            // The call never runs: it, and the step undoing it.
            (Some(GuardResponse::Rewind), _) if kind != GuardKind::Behaviour || raw.sighting.is_none() => {
                let tokens: u64 = step.calls().map(|call| call.args.to_string().len() as u64 / 4).sum::<u64>() * 2;
                (tokens, tokens as f64 * step.output_price())
            }
            (Some(GuardResponse::Rewind), Some((detector, key))) => {
                later(&|at, _| Some(seen[raw.turn].get(at).is_some_and(|step| step.iter().any(|(d, k, _)| d == detector && k == key))))
            }
            _ => (0, 0.0),
        };
        let n = per_step.entry((raw.turn, raw.step)).or_default();
        let id = format!("{}:{}:{}:{n}", transcript.session, transcript.agent.as_deref().unwrap_or("main"), step.entry);
        *n += 1;
        hits.push(BacktestHit {
            id,
            session: transcript.session.clone(),
            title: transcript.title.clone(),
            agent: transcript.agent.clone(),
            turn: raw.turn,
            step: raw.step,
            entry: step.entry.clone(),
            at: step.at,
            response: raw.response,
            summary: raw.summary,
            excerpt: raw.excerpt,
            context: context_of(transcript, raw.turn, raw.step),
            tokens_saved,
            usd_saved,
            verdict: None,
        });
    }
    hits
}

fn short(text: &str) -> String {
    let line = text.trim();
    let mut out: String = line.chars().take(LINE_CHARS).collect();
    if out.len() < line.len() {
        out.push('…');
    }
    out
}

/// The turn's request and the steps around step `at`.
fn context_of(transcript: &Transcript, turn: usize, at: usize) -> Vec<ContextLine> {
    let turn = &transcript.turns[turn];
    let mut lines = Vec::new();
    if !turn.user.trim().is_empty() {
        lines.push(ContextLine { kind: ContextKind::User, text: short(&turn.user), hit: false });
    }
    let first = at.saturating_sub(2);
    if first > 0 {
        lines.push(ContextLine { kind: ContextKind::Text, text: format!("… {first} earlier step(s)"), hit: false });
    }
    for (index, step) in turn.steps.iter().enumerate().take(at + 2).skip(first) {
        let hit = index == at;
        for block in &step.blocks {
            match block {
                Block::Thinking(text) => lines.push(ContextLine { kind: ContextKind::Thinking, text: short(text), hit }),
                Block::Text(text) => lines.push(ContextLine { kind: ContextKind::Text, text: short(text), hit }),
                Block::Call(call) => {
                    lines.push(ContextLine { kind: ContextKind::Call, text: describe(&call.name, &call.args), hit });
                    if let Some(result) = &call.result {
                        let kind = if result.is_error { ContextKind::Error } else { ContextKind::Result };
                        let first_line = result.output.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
                        lines.push(ContextLine { kind, text: short(first_line), hit });
                    }
                }
            }
        }
    }
    let left = turn.steps.len().saturating_sub(at + 2);
    if left > 0 {
        lines.push(ContextLine { kind: ContextKind::Text, text: format!("… {left} more step(s)"), hit: false });
    }
    lines
}

/// "would have fired 7× in 30 chats · ~$4.10 saved".
pub fn headline(result: &Backtest) -> String {
    let fired = match result.hits.len() {
        0 => "wouldn't have fired".to_owned(),
        1 => "would have fired once".to_owned(),
        n => format!("would have fired {n}×"),
    };
    let chats = if result.chats == 1 { "1 chat".to_owned() } else { format!("{} chats", result.chats) };
    let mut line = format!("{fired} in {chats}");
    if result.usd_saved >= 0.005 {
        line.push_str(&format!(" · ~${:.2} saved", result.usd_saved));
    } else if result.tokens_saved > 0 {
        line.push_str(&format!(" · ~{} tokens saved", result.tokens_saved));
    }
    line
}
