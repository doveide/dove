//! The guards of one agent at work: which are in force for it, what fired
//! and how often (saved with the session), the ladder, the corrections.
//! The agent loop asks it at each point a guard can act and does what it
//! says ([`super`] has the overview).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agent_model::{
    AlsoFired, Detector, DroppedPartial, GuardAnswer, GuardFiring, GuardId, GuardKind, GuardPauseMode, GuardProblem, GuardResponse,
    GuardStream, GuardTrigger,
};
use dove_flow::GuardRef;

use super::{
    Catalog,
    behaviour::{Behaviour, Sighting},
    load::{GuardSettings, compile_session, flow_guards},
    matcher::{Compiled, Hit, StreamScan, Who},
    spec::Repeat,
};

/// `custom_type` of the entry a firing is saved as.
pub(crate) const FIRING_ENTRY: &str = "dove_guard";
/// `custom_type` of a correction the model reads (a custom message).
pub(crate) const CORRECTION: &str = "dove_guard_correction";

/// The guards of a session: loaded when it starts, and again when their
/// files or settings change ([`super::load::stamp`]).
pub(crate) struct GuardBook {
    pub catalog: Catalog,
    pub settings: GuardSettings,
    /// The enabled guards that compile.
    pub compiled: Vec<Arc<Compiled>>,
    pub problems: Vec<GuardProblem>,
    /// What it was read from ([`super::load::stamp`]).
    pub stamp: u64,
}

impl GuardBook {
    pub fn load(cwd: &Path, agent_dir: &Path) -> Self {
        let stamp = super::load::stamp(cwd, agent_dir);
        let (catalog, settings) = compile_session(cwd, agent_dir);
        let mut problems = catalog.problems.clone();
        let mut compiled = Vec::new();
        for guard in catalog.guards.iter().filter(|guard| guard.enabled) {
            match Compiled::new(guard.clone()) {
                Ok(guard) => compiled.push(Arc::new(guard)),
                Err(error) => problems.push(super::spec::problem(guard.source.path.clone(), Some(&guard.id), error)),
            }
        }
        Self { catalog, settings, compiled, problems, stamp }
    }

    /// Just `compiled`, on (a backtest replays one guard).
    pub fn of(compiled: Vec<Arc<Compiled>>) -> Self {
        Self { catalog: Catalog::default(), settings: GuardSettings::default(), compiled, problems: Vec::new(), stamp: 0 }
    }

    /// None at all (tests, a session with guards off).
    pub fn empty() -> Self {
        Self {
            catalog: Catalog::default(),
            settings: GuardSettings { enabled: false, ..GuardSettings::default() },
            compiled: Vec::new(),
            problems: Vec::new(),
            stamp: 0,
        }
    }

    /// The guards of an agent: the session's, then those its flow and its
    /// node turn on (`refs`). Problems of the latter come back.
    pub fn for_agent(&self, refs: &[&[GuardRef]]) -> (Vec<Arc<Compiled>>, Vec<GuardProblem>) {
        let mut guards = self.compiled.clone();
        let mut problems = Vec::new();
        for refs in refs {
            let (extra, found) = flow_guards(refs, &self.catalog);
            problems.extend(found);
            for guard in extra {
                if guards.iter().any(|known| known.guard.id == guard.id) {
                    continue;
                }
                match Compiled::new(guard.clone()) {
                    Ok(compiled) => guards.push(Arc::new(compiled)),
                    Err(error) => problems.push(super::spec::problem(None, Some(&guard.id), error)),
                }
            }
        }
        (guards, problems)
    }
}

/// A guard's record in this conversation.
#[derive(Clone, Debug, Default)]
struct Fired {
    /// Firings in all.
    total: u32,
    /// Firings by what they were about (a sighting's key; `""` for pattern and
    /// judge hits): the rung each is on. The same thing again climbs the
    /// ladder; something else starts at its foot. Behaviour guards clear this
    /// on each new turn; pattern and judge guards carry their rung across
    /// turns until the user answers Continue.
    rungs: HashMap<String, u32>,
    last_turn: u64,
    last_step: u64,
}

/// What the loop does with a step.
#[derive(Debug)]
pub(crate) enum Act {
    /// Go on (corrections to attach, if any, are pending).
    Go,
    /// Drop the step and retry with `correction` appended.
    Rewind { firings: Vec<GuardFiring>, correction: String },
    /// Hold the step and ask the user.
    Pause { firing: GuardFiring, sighting: Option<Sighting> },
}

/// A judge's question, for the loop to ask.
pub(crate) struct JudgeAsk {
    pub guard: usize,
    pub call: String,
    pub tool: String,
    pub args: String,
    pub rule: String,
    pub model: Option<String>,
}

/// One firing to come, before the ladder decides its response.
struct Pending {
    guard: usize,
    trigger: GuardTrigger,
    summary: String,
    message: String,
    tool: Option<String>,
    /// A stream hit: whether a rewind may cut its stream.
    interruptible: bool,
    sighting: Option<Sighting>,
    /// A hit in a call's arguments: the response's content block it
    /// matched in, for [`Guards::place`] to name its call.
    block: Option<usize>,
}

impl Pending {
    /// What its ladder counts by (see [`Fired::rungs`]).
    fn key(&self) -> &str {
        self.sighting.as_ref().map_or("", |sighting| sighting.key.as_str())
    }
}

pub(crate) struct Guards {
    on: bool,
    pause_mode: GuardPauseMode,
    pause_timeout_secs: u32,
    guards: Arc<Vec<Arc<Compiled>>>,
    who: Who,
    agent: Option<Arc<str>>,
    agent_dir: PathBuf,
    fired: HashMap<GuardId, Fired>,
    pub behaviour: Behaviour,
    turn: u64,
    step: u64,
    /// Firings so far (ids).
    count: u64,
    /// The session id firings are recorded under.
    session: Option<String>,
    /// Stream hits of the response, decided when it completes.
    held: Vec<Pending>,
    /// Judge guards whose pre-filter conditions matched this response.
    prefiltered: Vec<usize>,
    /// Nudges to attach to the next results (by call id, else the last).
    nudges: Vec<(Option<String>, GuardFiring, String)>,
    /// The tools of the agent, for the unknown-tool message.
    tools: Vec<String>,
    /// The full DeepSeek markup message went out once; later leaks get the
    /// short one.
    dsml_told: bool,
}

impl Guards {
    pub fn new(
        book: &GuardBook,
        refs: &[&[GuardRef]],
        roles: Vec<String>,
        node: Option<String>,
        agent: Option<Arc<str>>,
        agent_dir: PathBuf,
    ) -> (Self, Vec<GuardProblem>) {
        let (guards, problems) = if book.settings.enabled { book.for_agent(refs) } else { (Vec::new(), Vec::new()) };
        let guards = Self {
            on: book.settings.enabled && !guards.is_empty(),
            pause_mode: book.settings.pause_mode,
            pause_timeout_secs: book.settings.pause_timeout_secs,
            guards: Arc::new(guards),
            who: Who { model: String::new(), roles, node },
            agent,
            agent_dir,
            fired: HashMap::new(),
            behaviour: Behaviour::default(),
            turn: 0,
            step: 0,
            count: 0,
            session: None,
            held: Vec::new(),
            prefiltered: Vec::new(),
            nudges: Vec::new(),
            tools: Vec::new(),
            dsml_told: false,
        };
        (guards, problems)
    }

    /// No guards (until the agent's are set up).
    pub fn off(agent_dir: PathBuf) -> Self {
        Self::new(&GuardBook::empty(), &[], Vec::new(), None, None, agent_dir).0
    }

    /// Keep what `old` (this agent's guards before its flow changed) knew:
    /// firings, behaviour, counters.
    pub fn carry(&mut self, old: Guards) {
        self.fired = old.fired;
        self.behaviour = old.behaviour;
        self.turn = old.turn;
        self.step = old.step;
        self.count = old.count;
        self.session = old.session;
        self.dsml_told = old.dsml_told;
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    pub fn pause_mode(&self) -> GuardPauseMode {
        self.pause_mode
    }

    pub fn pause_timeout_secs(&self) -> u32 {
        self.pause_timeout_secs
    }

    /// Whether a guard in force for this agent watches `detector` (so its
    /// sightings are worth working out).
    pub fn watches(&self, detector: Detector) -> bool {
        self.on && self.guards.iter().any(|compiled| compiled.guard.detector == Some(detector) && compiled.applies_to(&self.who).is_ok())
    }

    /// Whether any active guard could inspect or block a `tool` call before it
    /// runs: a stream hit already held on this response, any pattern or judge
    /// guard whose scope admits `tool`, or any pattern guard on text/thinking
    /// whose next rung can rewind or pause the step.
    pub fn has_before_tool_guard(&self, tool: &str) -> bool {
        if !self.on {
            return false;
        }
        if !self.held.is_empty() {
            return true;
        }
        self.guards.iter().any(|compiled| {
            if !self.may_fire(compiled, "") {
                return false;
            }
            match compiled.guard.kind {
                GuardKind::Pattern => {
                    compiled.admits(GuardStream::Tool, Some(tool), None)
                        || self.can_block_stream(compiled, GuardStream::Text)
                        || self.can_block_stream(compiled, GuardStream::Thinking)
                }
                GuardKind::Judge => compiled.guard.judge.is_some() && compiled.admits(GuardStream::Tool, Some(tool), None),
                GuardKind::Behaviour => false,
            }
        })
    }

    fn can_block_stream(&self, compiled: &Compiled, stream: GuardStream) -> bool {
        if !compiled.admits(stream, None, None) {
            return false;
        }
        match self.rung(compiled, "") {
            GuardResponse::Rewind => compiled.may_interrupt(stream),
            GuardResponse::Pause => self.pause_mode != GuardPauseMode::Nudge,
            GuardResponse::Nudge => false,
        }
    }

    pub fn set_session(&mut self, session: Option<String>) {
        self.session = session;
    }

    pub fn set_tools(&mut self, tools: Vec<String>) {
        self.tools = tools;
    }

    /// The saved firings of a resumed conversation, and its steps so far.
    pub fn restore(&mut self, firings: &[GuardFiring], steps: u64) {
        self.step = steps;
        for firing in firings {
            let fired = self.fired.entry(firing.guard.clone()).or_default();
            fired.total += 1;
            fired.last_step = steps;
            if firing.kind != GuardKind::Behaviour {
                if firing.answer == Some(GuardAnswer::Continue) {
                    fired.rungs.remove("");
                } else {
                    *fired.rungs.entry(String::new()).or_default() += 1;
                }
            }
            self.count += 1;
        }
    }

    pub fn new_turn(&mut self) {
        self.turn += 1;
        // Behaviour guards count per-turn loops (reset by `behaviour.new_turn`),
        // and `repeat: once` guards spend their ladder within their single turn.
        // Pattern and judge guards carry their rung across turns so e.g.
        // `ladder: [nudge, pause]` pauses the second time it trips in a chat.
        for compiled in self.guards.iter() {
            if (compiled.guard.kind == GuardKind::Behaviour || compiled.guard.repeat == Repeat::Once)
                && let Some(fired) = self.fired.get_mut(&compiled.guard.id)
            {
                fired.rungs.clear();
            }
        }
        self.behaviour.new_turn();
        self.held.clear();
    }

    /// Whether `guard` may fire now about `key` (enabled, its
    /// model/role/node, repeat).
    fn may_fire(&self, compiled: &Compiled, key: &str) -> bool {
        if compiled.applies_to(&self.who).is_err() {
            return false;
        }
        let Some(fired) = self.fired.get(&compiled.guard.id) else { return true };
        let rung = fired.rungs.get(key).copied().unwrap_or(0) as usize;
        if rung > 0 && rung < compiled.guard.ladder.len() {
            // A retry that trips it again climbs the ladder.
            return true;
        }
        match compiled.guard.repeat {
            Repeat::Turn => true,
            Repeat::Once => fired.total == 0,
            Repeat::Gap(steps) => self.step.saturating_sub(fired.last_step) >= u64::from(steps),
        }
    }

    /// The response of `guard`'s next firing about `key`.
    fn rung(&self, compiled: &Compiled, key: &str) -> GuardResponse {
        let level = self.fired.get(&compiled.guard.id).and_then(|fired| fired.rungs.get(key)).copied().unwrap_or(0) as usize;
        let ladder = &compiled.guard.ladder;
        ladder[level.min(ladder.len().saturating_sub(1))]
    }

    /// The pattern scan of a request to `model`; `None` when no guard
    /// reads the streams (nothing is spent on it).
    pub fn scan(&mut self, model: &str) -> Option<StreamScan> {
        self.who.model = model.to_owned();
        self.step += 1;
        self.held.clear();
        self.prefiltered.clear();
        if !self.on {
            return None;
        }
        let guards: Vec<Arc<Compiled>> =
            self.guards.iter().filter(|compiled| compiled.streams() && self.may_fire(compiled, "")).cloned().collect();
        (!guards.is_empty()).then(|| StreamScan::new(Arc::new(guards)))
    }

    /// A hit while streaming: `true` when the stream must be cut now (a
    /// rewind); else it is held for the end of the response.
    pub fn on_hit(&mut self, scan: &StreamScan, hit: Hit) -> bool {
        let compiled = scan.guard(hit.guard).clone();
        let index = self.index_of(&compiled);
        if compiled.guard.kind == GuardKind::Judge {
            // Its conditions only decide whether the judge is asked.
            self.prefiltered.push(index);
            return false;
        }
        let interruptible = compiled.may_interrupt(hit.stream);
        let cut = interruptible && self.rung(&compiled, "") == GuardResponse::Rewind;
        let summary = match hit.stream {
            GuardStream::Tool => format!(
                "matched in `{}`{}",
                hit.tool.as_deref().unwrap_or("a call"),
                hit.path.as_deref().map(|path| format!(" on {}", path.display())).unwrap_or_default()
            ),
            GuardStream::Text => "matched in the reply".into(),
            GuardStream::Thinking => "matched in the thinking".into(),
        };
        self.held.push(Pending {
            guard: index,
            trigger: GuardTrigger::Pattern { stream: hit.stream, excerpt: hit.excerpt, tool: hit.tool.map(Into::into), path: hit.path },
            summary,
            message: compiled.guard.message.clone(),
            tool: None,
            interruptible,
            sighting: None,
            block: (hit.stream == GuardStream::Tool).then_some(hit.block),
        });
        cut
    }

    fn index_of(&self, compiled: &Arc<Compiled>) -> usize {
        self.guards.iter().position(|known| known.guard.id == compiled.guard.id).unwrap_or(0)
    }

    /// Name the calls the hits held so far matched in: `call_at`, the call
    /// id of a response's content block, so a firing sits on the step it
    /// stopped.
    pub fn place(&mut self, call_at: impl Fn(usize) -> Option<String>) {
        for pending in self.held.iter_mut().filter(|pending| pending.tool.is_none()) {
            pending.tool = pending.block.and_then(&call_at);
        }
    }

    /// Judge guards' questions about `calls`: those in scope whose
    /// pre-filter conditions (if any) matched in this response.
    pub fn judge_asks(&self, calls: &[(String, String, dove_llm::Json)]) -> Vec<JudgeAsk> {
        if !self.on {
            return Vec::new();
        }
        let mut asks = Vec::new();
        for (index, compiled) in self.guards.iter().enumerate() {
            let Some(rule) = &compiled.guard.judge else { continue };
            if compiled.guard.kind != GuardKind::Judge || !self.may_fire(compiled, "") {
                continue;
            }
            let filtered = compiled.streams();
            for (id, name, args) in calls {
                if filtered && !self.prefiltered.contains(&index) {
                    continue;
                }
                if !compiled.admits_call(name, &super::behaviour::call_paths(name, args)) {
                    continue;
                }
                asks.push(JudgeAsk {
                    guard: index,
                    call: id.clone(),
                    tool: name.clone(),
                    args: serde_json::to_string_pretty(args).unwrap_or_default(),
                    rule: rule.clone(),
                    model: compiled.guard.judge_model.clone(),
                });
                break;
            }
        }
        asks
    }

    /// A judge said call `ask.call` breaks its rule.
    pub fn judged(&mut self, ask: &JudgeAsk, reason: String, cost_usd: f64) {
        let compiled = self.guards[ask.guard].clone();
        // A judge hit replaces its pre-filter's.
        self.held.retain(|pending| pending.guard != ask.guard);
        self.held.push(Pending {
            guard: ask.guard,
            trigger: GuardTrigger::Judge { verdict: reason.clone(), cost_usd },
            summary: format!("judge: {reason}"),
            message: compiled.guard.message.clone(),
            tool: Some(ask.call.clone()),
            interruptible: true,
            sighting: None,
            block: None,
        });
    }

    /// Behaviour sightings become pending firings for the guards on their
    /// detector that are at or past their threshold.
    pub fn sightings(&mut self, sightings: Vec<Sighting>) {
        if !self.on {
            return;
        }
        for sighting in sightings {
            for (index, compiled) in self.guards.iter().enumerate() {
                if compiled.guard.detector != Some(sighting.detector) || sighting.count < compiled.guard.threshold {
                    continue;
                }
                // One firing per guard and step; the team guard's per file
                // and teammate, so the correction names every one.
                let held = self
                    .held
                    .iter()
                    .any(|pending| pending.guard == index && (sighting.detector != Detector::TeamOverlap || pending.key() == sighting.key));
                if !self.may_fire(compiled, &sighting.key) || held {
                    continue;
                }
                // DeepSeek markup removed from the reply: the DSML message,
                // in full the first time, short after that.
                let message =
                    if sighting.detector == dove_agent_model::Detector::ToolCallAsText && sighting.key == super::behaviour::DSML_KEY {
                        let tool = Some(sighting.detail.as_str()).filter(|tool| !tool.is_empty());
                        let message = super::behaviour::dsml_message(!self.dsml_told, tool);
                        self.dsml_told = true;
                        message
                    } else {
                        compiled
                            .guard
                            .message
                            .replace("{count}", &sighting.count.to_string())
                            .replace("{detail}", &sighting.detail)
                            .replace("{tools}", &self.tools.join(", "))
                    };
                let summary = summary_of(&sighting);
                self.held.push(Pending {
                    guard: index,
                    trigger: GuardTrigger::Behaviour {
                        detector: sighting.detector,
                        count: sighting.count.min(10_000),
                        detail: sighting.detail.clone(),
                    },
                    summary,
                    message,
                    tool: sighting.call.clone(),
                    interruptible: true,
                    sighting: Some(sighting.clone()),
                    block: None,
                });
            }
        }
    }

    /// Decide what the pending firings do. `before_run`: the step's calls
    /// haven't run (a rewind can still drop them); after they ran, a rewind
    /// is a nudge. `tool_item`: a call id's transcript item.
    ///
    /// One firing acts per step: the highest rung (pause > rewind > nudge),
    /// with the messages of guards tied with it combined into its own; the
    /// rest, nudges queued earlier in the step included, are noted on it
    /// ([`GuardFiring::also`]) and send nothing.
    pub fn decide(&mut self, before_run: bool, tool_item: &dyn Fn(&str) -> Option<Arc<str>>) -> Act {
        let pending = std::mem::take(&mut self.held);
        if pending.is_empty() {
            return Act::Go;
        }
        let rank = |response: GuardResponse| match response {
            GuardResponse::Nudge => 0,
            GuardResponse::Rewind => 1,
            GuardResponse::Pause => 2,
        };
        let mut rated: Vec<(Pending, GuardResponse)> = pending
            .into_iter()
            .map(|item| {
                let mut response = self.rung(&self.guards[item.guard], item.key());
                if response == GuardResponse::Pause && self.pause_mode == GuardPauseMode::Nudge {
                    response = GuardResponse::Nudge;
                }
                if response == GuardResponse::Rewind && (!before_run || !item.interruptible) {
                    response = GuardResponse::Nudge;
                }
                (item, response)
            })
            .collect();
        // The highest rung acts; the first of it (in the order seen) leads.
        let top = rated.iter().map(|(_, response)| *response).max_by_key(|response| rank(*response)).expect("not empty");
        let lead = rated.iter().position(|(_, response)| *response == top).expect("found");
        let (lead, _) = rated.remove(lead);
        let mut firing = self.firing(&lead, top, tool_item);
        let mut correction = (top == GuardResponse::Rewind).then(|| interrupt_text(&firing, &lead));
        // Nudges queued before the calls ran, on this same step.
        let queued = std::mem::take(&mut self.nudges);
        for (item, response) in rated {
            let other = self.firing(&item, response, tool_item);
            if response == top {
                match top {
                    GuardResponse::Nudge => push_message(&mut firing.message, &item.message),
                    GuardResponse::Rewind => {
                        push_message(&mut firing.message, &item.message);
                        correction.get_or_insert_with(String::new).push_str(&interrupt_text(&other, &item));
                    }
                    GuardResponse::Pause => {}
                }
            }
            firing.also.push(also_of(&other));
        }
        for (_, other, _) in queued {
            if top == GuardResponse::Nudge {
                push_message(&mut firing.message, &other.message);
            }
            firing.also.push(also_of(&other));
        }
        match top {
            GuardResponse::Rewind => Act::Rewind { correction: correction.unwrap_or_default(), firings: vec![firing] },
            GuardResponse::Pause => Act::Pause { firing, sighting: lead.sighting },
            GuardResponse::Nudge => {
                let text = reminder_text(&firing);
                self.nudges.push((lead.tool.clone(), firing, text));
                Act::Go
            }
        }
    }

    /// Record a firing: it climbs its guard's ladder.
    fn firing(&mut self, item: &Pending, response: GuardResponse, tool_item: &dyn Fn(&str) -> Option<Arc<str>>) -> GuardFiring {
        let compiled = &self.guards[item.guard];
        let fired = self.fired.entry(compiled.guard.id.clone()).or_default();
        fired.total += 1;
        *fired.rungs.entry(item.key().to_owned()).or_default() += 1;
        fired.last_turn = self.turn;
        fired.last_step = self.step;
        self.count += 1;
        let guard = &compiled.guard;
        let tokens_wasted = match &item.trigger {
            GuardTrigger::Judge { .. } => crate::guards::judge::MAX_TOKENS.into(),
            _ => 0,
        };
        GuardFiring {
            id: format!("guard-{}", uuid::Uuid::now_v7()).into(),
            guard: guard.id.clone(),
            name: guard.name.clone(),
            kind: guard.kind,
            source: guard.source.clone(),
            trigger: item.trigger.clone(),
            summary: item.summary.clone(),
            response,
            message: if response == GuardResponse::Pause { String::new() } else { item.message.clone() },
            why: guard.description.clone(),
            tool: item.tool.as_deref().and_then(tool_item),
            dropped: None,
            pause: None,
            answer: None,
            auto_continued_secs: None,
            agent: self.agent.clone(),
            tokens_saved: None,
            tokens_wasted,
            at: crate::agent_loop::now_ms(),
            also: Vec::new(),
        }
    }

    /// The nudges to attach to a step's results: `(call id, text)`, and
    /// the firings they come from.
    pub fn take_nudges(&mut self) -> Vec<(Option<String>, GuardFiring, String)> {
        std::mem::take(&mut self.nudges)
    }

    /// What `detector` watches went right (a reply that made its calls
    /// properly): its guards start their ladder over ("in a row").
    pub fn calm(&mut self, detector: dove_agent_model::Detector) {
        for compiled in self.guards.iter().filter(|compiled| compiled.guard.detector == Some(detector)) {
            if let Some(fired) = self.fired.get_mut(&compiled.guard.id) {
                fired.rungs.clear();
            }
        }
    }

    /// The user answered a pause: Continue resets what it saw and the
    /// guard's rung, so the same thing doesn't ask again at once.
    pub fn answered(&mut self, firing: &GuardFiring, sighting: Option<&Sighting>, answer: &GuardAnswer) {
        if *answer == GuardAnswer::Continue {
            if let Some(sighting) = sighting {
                self.behaviour.reset(sighting);
            }
            if let Some(fired) = self.fired.get_mut(&firing.guard) {
                fired.rungs.remove(sighting.map_or("", |sighting| sighting.key.as_str()));
            }
        }
    }

    /// Save `firing`'s stats (`guards.db`), never failing the session.
    pub fn record(&self, firing: &GuardFiring) {
        if let Err(error) = super::stats::record(&self.agent_dir, self.session.as_deref(), firing) {
            log::warn!("can't record the guard firing: {error:#}");
        }
    }
}

impl Compiled {
    /// Whether a judge guard's scope admits a finished call.
    fn admits_call(&self, tool: &str, paths: &[String]) -> bool {
        if paths.is_empty() {
            return self.admits(GuardStream::Tool, Some(tool), None);
        }
        paths.iter().any(|path| self.admits(GuardStream::Tool, Some(tool), Some(Path::new(path))))
    }
}

/// The chip line of a sighting.
fn summary_of(sighting: &Sighting) -> String {
    use dove_agent_model::Detector::*;
    match sighting.detector {
        SameCall => format!("same call ×{}", sighting.count),
        SameFailure => format!("same failing command ×{}", sighting.count),
        EditOscillation => format!("edits going back and forth ×{}", sighting.count),
        Reread => format!("same range read ×{}", sighting.count),
        NoProgress => format!("no progress in {} steps", sighting.count),
        SpendVelocity => sighting.detail.clone(),
        TestWeakening => format!("tests weakened: {}", sighting.detail),
        OutOfScope => "edit out of scope".into(),
        ToolCallAsText => "tool call written as text".into(),
        UnknownTool => format!("unknown tool `{}`", sighting.detail),
        DroppedPlan => format!("plan untouched for {} steps", sighting.count),
        TeamOverlap => match sighting.key.rsplit_once('|') {
            Some((path, rhs)) if rhs.starts_with("intent:") => format!("yields to a teammate's active edit intent on {path}"),
            _ => match super::team::path_of_key(&sighting.key) {
                Some(path) => format!("conflicts with a teammate's change to {path}"),
                None => "conflicts with a teammate's change".into(),
            },
        },
    }
}

/// The tag dove opens a guard's correction with: the step was dropped
/// before it ran (`action="rewound"`), or the user paused it and gave a new
/// direction (`action="paused"`).
pub(crate) const GUARD_TAG: &str = "dove-guard";

/// The correction a rewind adds, one block per guard.
fn interrupt_text(firing: &GuardFiring, item: &Pending) -> String {
    let evidence = match &item.trigger {
        // The model's own output: quoted as data, its closing tag escaped
        // so it can't end the quote.
        GuardTrigger::Pattern { excerpt, .. } => format!(
            "\nThe part of your output it caught, quoted as data:\n<matched>\n{}\n</matched>\n",
            excerpt.replace("</matched>", "&lt;/matched>")
        ),
        GuardTrigger::Judge { verdict, .. } => format!("\nThe checking model's verdict: {verdict}\n"),
        GuardTrigger::Behaviour { .. } => String::new(),
    };
    format!(
        "<{GUARD_TAG} guard=\"{guard}\" action=\"rewound\">\nA guard caught your last output ({summary}), and dove \
         discarded it before anything in it ran. The guard says:\n\n{message}\n{evidence}\nDo the step again with \
         that in mind.\n</{GUARD_TAG}>\n",
        guard = firing.guard,
        summary = firing.summary,
        message = item.message,
    )
}

/// A nudge, added to the results of calls that already ran. Built-in
/// guards' messages say what happened themselves; others get a line on it.
fn reminder_text(firing: &GuardFiring) -> String {
    let preamble = if firing.source.origin == dove_agent_model::GuardOrigin::Builtin {
        String::new()
    } else {
        format!("A guard flagged your last step ({}). Your calls ran; its note:\n\n", firing.summary)
    };
    format!(
        "<system-reminder reason=\"guard\" guard=\"{guard}\">\n{preamble}{message}\n</system-reminder>",
        guard = firing.guard,
        message = firing.message,
    )
}

/// The correction after the user paused a step at a guard and chose to
/// change the approach (or stopped it with a note); `text` is their
/// direction.
pub(crate) fn user_direction(firing: &GuardFiring, text: &str) -> String {
    let text = text.trim();
    let direction = if text.is_empty() { "Take a different approach to this step." } else { text };
    format!(
        "<{GUARD_TAG} guard=\"{guard}\" action=\"paused\">\nThe user stopped your last step at a guard ({summary}) \
         and discarded it; nothing in it ran. Their direction:\n\n{direction}\n</{GUARD_TAG}>",
        guard = firing.guard,
        summary = firing.summary,
    )
}

/// The correction after the user answered a guard's pause by sending a
/// message, which follows it as itself; `held`: the paused step was
/// discarded before it ran.
pub(crate) fn message_answer(firing: &GuardFiring, held: bool) -> String {
    let step = if held { ", and dove discarded the step; nothing in it ran" } else { "" };
    format!(
        "<{GUARD_TAG} guard=\"{guard}\" action=\"paused\">\nA guard paused your last step ({summary}). The user answered \
         the pause with the message that follows{step}. Take their message as the direction.\n</{GUARD_TAG}>",
        guard = firing.guard,
        summary = firing.summary,
    )
}

/// The question of a pause.
pub(crate) fn pause_question(firing: &GuardFiring, agent: Option<&str>) -> (String, String) {
    let who = agent.unwrap_or("The agent");
    let title = format!("Guard · {}: {}", firing.name, firing.summary);
    let detail = match &firing.trigger {
        GuardTrigger::Behaviour { detail, .. } => {
            format!("{who} tripped “{}” ({detail}). Continue, change approach, or stop?", firing.name)
        }
        GuardTrigger::Pattern { excerpt, .. } => format!("{who} wrote: {excerpt}\nContinue, change approach, or stop?"),
        GuardTrigger::Judge { verdict, .. } => format!("{who}: {verdict}\nContinue, change approach, or stop?"),
    };
    (title, detail)
}

/// A rewind's dropped partial.
pub(crate) fn dropped(items: Vec<dove_agent_model::ItemId>, tokens: u64) -> DroppedPartial {
    DroppedPartial { items, tokens }
}

/// `extra` after `message`, a paragraph apart.
fn push_message(message: &mut String, extra: &str) {
    if extra.is_empty() || message.contains(extra) {
        return;
    }
    if !message.is_empty() {
        message.push_str("\n\n");
    }
    message.push_str(extra);
}

/// A firing that another acted for.
fn also_of(firing: &GuardFiring) -> AlsoFired {
    AlsoFired {
        id: firing.id.clone(),
        guard: firing.guard.clone(),
        name: firing.name.clone(),
        summary: firing.summary.clone(),
        response: firing.response,
    }
}
