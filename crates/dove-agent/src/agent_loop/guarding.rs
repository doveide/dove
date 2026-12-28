//! Guards in the turn: where the agent asks its [`Guards`] and does what
//! they say (`guards::engine`). A session where nothing fires sends and
//! saves exactly what it would without guards.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent_model::{
    Approval, ApprovalKind, ApprovalOption, Event, GUARD_CHANGE, GUARD_CONTINUE, GUARD_STOP, GuardAnswer, GuardFiring, GuardPauseMode,
    GuardResponse, ItemId, NoticeLevel, Status,
};
use dove_llm::{AssistantMessage, Content, Json, Model, StopReason, StreamOptions, ToolResultMessage};

use super::{Agent, Block, text_of, tool_calls};
use crate::{
    guards::{
        behaviour::{self, Planned, Ran, Sighting},
        engine::{Act, CORRECTION, FIRING_ENTRY, GuardBook, Guards, dropped, message_answer, pause_question, user_direction},
        judge,
    },
    session::{Entry, EntryBody},
    team::{
        state::{IntentDecision, Team},
        wire::{DEFAULT_INTENT_TTL_MS, IntentClaim, RepoIdentity, normalize_intent_path},
    },
    tools::{ToolCx, bash, edit, write},
};

/// Soft pre-write [`IntentClaim`] leases held by the running step; released
/// per-call as each tool finishes, or all at once when the step finishes, is
/// dropped, or the agent exits.
#[derive(Default)]
pub(super) struct ActiveIntents(Vec<(String, Arc<Team>, IntentClaim)>);

impl ActiveIntents {
    fn replace(&mut self, next: Vec<(String, Arc<Team>, IntentClaim)>) {
        self.release_all();
        self.0 = next;
    }

    fn extend_for_call(&mut self, next: Vec<(String, Arc<Team>, IntentClaim)>) {
        self.0.extend(next);
    }

    fn has_call(&self, call_id: &str) -> bool {
        self.0.iter().any(|(id, _, _)| id == call_id)
    }

    fn claims_for(&self, call_id: &str) -> Vec<(Arc<Team>, IntentClaim)> {
        self.0.iter().filter(|(id, _, _)| id == call_id).map(|(_, team, claim)| (team.clone(), claim.clone())).collect()
    }

    pub(super) fn release_call(&mut self, call_id: &str) {
        let mut i = 0;
        while i < self.0.len() {
            if self.0[i].0 == call_id {
                let (_, team, claim) = self.0.swap_remove(i);
                team.release_local_intent(&claim.to_release());
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn release_all(&mut self) {
        for (_, team, claim) in self.0.drain(..) {
            team.release_local_intent(&claim.to_release());
        }
    }
}

impl Drop for ActiveIntents {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// A call that ran, as the behaviour detectors read it.
pub(super) struct RanCall {
    pub id: String,
    pub name: String,
    pub args: Json,
    pub is_error: bool,
    pub output: String,
    pub diffs: Vec<dove_agent_model::Diff>,
    pub plan: bool,
    pub item: ItemId,
}

/// What the loop does with a step after the guards looked at it.
pub(super) enum Guarded {
    Go,
    /// The step was dropped; request again (a correction was added).
    Retry,
    /// The user stopped the turn.
    Stop,
}

/// What the loop does after a step's calls ran.
pub(super) struct After {
    /// The user stopped the turn.
    pub stop: bool,
    /// A correction to add after the results (the turn goes on).
    pub correction: Option<String>,
}

impl Agent {
    /// This agent's guards: the session's, its flow's and its node's.
    pub(super) fn init_guards(&mut self) -> Vec<dove_agent_model::GuardProblem> {
        let book: Arc<GuardBook> = self.shared.guards();
        let compiled = self.shared.flow();
        let node_agent = self.node.as_ref().and_then(|node| compiled.agent(node));
        let mut roles = Vec::new();
        match &self.agent_name {
            None => roles.push("main".to_owned()),
            Some(name) => {
                roles.push(name.to_lowercase());
                roles.push("sub".to_owned());
            }
        }
        if let Some(agent) = node_agent {
            roles.push(agent.def.name.to_lowercase());
            roles.push(agent.role.to_lowercase());
        }
        let flow_refs = compiled.flow.guards.as_slice();
        let node_refs = node_agent.map_or(&[][..], |agent| agent.guards.as_slice());
        let node = self.node.as_ref().map(|node| node.to_string());
        let (guards, problems) =
            Guards::new(&book, &[flow_refs, node_refs], roles, node, self.agent_name.clone(), self.shared.agent_dir.clone());
        let old = std::mem::replace(&mut self.guards, guards);
        self.guards.carry(old);
        problems
    }

    /// Report the guards that couldn't be used (the session's, at start).
    pub(super) fn report_guard_problems(&mut self, mut problems: Vec<dove_agent_model::GuardProblem>) {
        if self.agent_name.is_none() {
            problems.splice(0..0, self.shared.guards().problems.iter().cloned());
        }
        if problems.is_empty() {
            return;
        }
        let names: Vec<String> = problems
            .iter()
            .map(|problem| match (&problem.guard, &problem.path) {
                (Some(guard), _) => format!("`{guard}`: {}", problem.error),
                (None, Some(path)) => format!("{}: {}", path.display(), problem.error),
                (None, None) => problem.error.clone(),
            })
            .collect();
        self.notice(NoticeLevel::Warning, format!("Some guards were skipped:\n{}", names.join("\n")));
        (self.emit)(Event::GuardProblems(problems));
    }

    /// A resumed conversation: its firings shown again (after the replayed
    /// transcript) and counted (a `once` guard stays spent).
    pub(super) fn restore_guards(&mut self, branch: &[Entry]) {
        let mut firings: Vec<GuardFiring> = Vec::new();
        let mut steps = 0;
        for entry in branch {
            match &entry.body {
                EntryBody::Custom { custom_type, data } if custom_type == FIRING_ENTRY => {
                    if let Ok(firing) = serde_json::from_value::<GuardFiring>(data.clone()) {
                        match firings.iter_mut().find(|known| known.id == firing.id) {
                            Some(known) => *known = firing,
                            None => firings.push(firing),
                        }
                    }
                }
                EntryBody::Message { message: dove_llm::Message::Assistant(_) } => steps += 1,
                _ => {}
            }
        }
        self.guards.set_session(self.log.session().map(|id| id.to_string()));
        self.guards.restore(&firings, steps);
        for firing in firings {
            (self.emit)(Event::Guard(firing));
        }
    }

    /// Show a firing, save it with the conversation and in the stats.
    fn guard_emit(&mut self, firing: &GuardFiring) {
        if let Ok(data) = serde_json::to_value(firing) {
            self.persist(EntryBody::Custom { custom_type: FIRING_ENTRY.into(), data });
        }
        self.guards.set_session(self.log.session().map(|id| id.to_string()));
        self.guards.record(firing);
        (self.emit)(Event::Guard(firing.clone()));
        if let Some(auto) = &mut self.auto {
            auto.guard(firing, self.requests);
        }
    }

    /// A correction the model reads next (not a user message).
    pub(super) fn add_correction(&mut self, text: String) {
        self.persist(EntryBody::CustomMessage { custom_type: CORRECTION.into(), content: text });
    }

    /// A text or thinking delta: `true` when a guard cuts the stream.
    pub(super) fn guard_text(&mut self, index: usize, delta: &str, thinking: bool) -> bool {
        let Some(scan) = &mut self.scan else { return false };
        match scan.text(index, delta, thinking) {
            Some(hit) => self.guards.on_hit(scan, hit),
            None => false,
        }
    }

    pub(super) fn guard_tool_start(&mut self, index: usize, name: &str) {
        if let Some(scan) = &mut self.scan {
            scan.tool_start(index, name);
        }
    }

    pub(super) fn guard_tool_delta(&mut self, index: usize, partial_json: &str) -> bool {
        let Some(scan) = &mut self.scan else { return false };
        match scan.tool_delta(index, partial_json) {
            Some(hit) => self.guards.on_hit(scan, hit),
            None => false,
        }
    }

    /// The transcript items of the blocks a rewind drops.
    pub(super) fn dropped_items(blocks: &std::collections::BTreeMap<usize, Block>) -> Vec<ItemId> {
        blocks
            .values()
            .map(|block| match block {
                Block::Text { item, .. } | Block::Thinking { item, .. } | Block::Tool { item, .. } => item.clone(),
            })
            .collect()
    }

    fn tool_item_of(&self) -> impl Fn(&str) -> Option<Arc<str>> + use<> {
        let items: HashMap<String, ItemId> = self.tool_items.iter().map(|(id, call)| (id.clone(), call.id.clone())).collect();
        move |id: &str| items.get(id).cloned()
    }

    /// A guard cut the stream: the request is stopped and what it showed
    /// comes back to be dropped.
    pub(super) fn cut_stream(
        &mut self,
        model: &Model,
        blocks: &std::collections::BTreeMap<usize, Block>,
        request_abort: &dove_llm::AbortSignal,
    ) -> super::Streamed {
        request_abort.abort();
        let items = Self::dropped_items(blocks);
        let message = self.partial(model, blocks);
        super::Streamed::Guarded(message, items)
    }
    /// A response streamed to its end (`cut`: a guard cut it, `dropped`
    /// its shown items): its end-of-stream matches, the behaviour seen
    /// before its calls run and the judges; then the ladder. Rewinds and a
    /// changed approach drop it (its cost is counted) and add the
    /// correction; a pause asks the user first.
    pub(super) fn guard_response(
        &mut self,
        model: &Model,
        message: &mut AssistantMessage,
        cut: bool,
        dropped_items: Vec<ItemId>,
    ) -> Guarded {
        // DeepSeek markup the stream couldn't heal was removed from the
        // reply (`stream_with`); the tool-call-as-text guard tells the model.
        let dsml_leaked = std::mem::take(&mut self.dsml_leaked);
        if !self.guards.is_on() {
            self.scan = None;
            return Guarded::Go;
        }
        if let Some(mut scan) = self.scan.take() {
            if !cut {
                for hit in scan.finish() {
                    self.guards.on_hit(&scan, hit);
                }
            }
            for error in std::mem::take(&mut scan.errors) {
                log::warn!("guard: {error}");
            }
        }
        // Gateway calls are judged as the tool they run; an on-demand tool
        // called by its own name is a known tool.
        let calls = self.resolved_calls(&tool_calls(message));
        if !cut {
            // A pattern that matched in a call's arguments acts on that call.
            self.guards.place(|block| match message.content.get(block) {
                Some(Content::ToolCall { id, .. }) => Some(id.clone()),
                _ => None,
            });
            let tools = self.callable_names();
            self.guards.set_tools(tools.clone());
            let planned: Vec<Planned> = calls.iter().map(|(id, name, args)| Planned { id, name, args }).collect();
            let roots: Vec<std::path::PathBuf> = self
                .run_ctx
                .paths
                .iter()
                .flat_map(|paths| [Some(&paths.main), paths.given.as_ref(), Some(&paths.copy)].into_iter().flatten().cloned())
                .collect();
            let mut seen = self.guards.behaviour.before(&planned, &tools, &self.cwd, &roots, Some(&self.run_ctx.scratch));
            // An edit outside the project that asks you first is yours to
            // answer on its request card (which shows the change), not the
            // guard's to discard.
            seen.retain(|sighting| {
                sighting.detector != dove_agent_model::Detector::OutOfScope
                    || !calls.iter().any(|(id, name, args)| {
                        sighting.call.as_deref() == Some(id.as_str()) && self.policy.asks_outside(name, args, &self.cwd)
                    })
            });
            seen.extend(self.team_sightings(&calls, false));
            if calls.is_empty() {
                // Healed calls arrived as calls: only what is left as text counts.
                let written = match dsml_leaked {
                    Some(tool) => Some(crate::guards::behaviour::dsml_leak(tool)),
                    None => self.guards.behaviour.text(&text_of(&message.content), &tools),
                };
                seen.extend(written);
            } else {
                // Calls made properly: the "in a row" count starts over.
                self.guards.calm(dove_agent_model::Detector::ToolCallAsText);
            }
            self.guards.sightings(seen);
            self.ask_judges(&calls);
        }
        let item_of = self.tool_item_of();
        match self.guards.decide(true, &item_of) {
            Act::Go => Guarded::Go,
            Act::Rewind { mut firings, correction } => {
                self.drop_step(model, message, &dropped_items, &mut firings);
                for firing in &firings {
                    self.guard_emit(firing);
                }
                self.add_correction(correction);
                Guarded::Retry
            }
            Act::Pause { firing, sighting } => match self.guard_pause(firing, sighting, true) {
                Answered::Go => Guarded::Go,
                Answered::Correct(text) => {
                    self.drop_step(model, message, &dropped_items, &mut []);
                    self.add_correction(text);
                    // A message that answered the pause follows its correction.
                    self.deliver_steering();
                    Guarded::Retry
                }
                Answered::Stop => {
                    self.active_intents.release_all();
                    Guarded::Stop
                }
            },
        }
    }

    /// Live Share: the planned `edit`s, `write`s, and mutating `bash` commands
    /// that would conflict with a teammate's change in a shared repository, or
    /// yield to a remote peer's higher-priority pre-write [`IntentClaim`].
    ///
    /// When `is_recheck` is `true` (per-call re-check before launching one tool
    /// in a batch), existing leases held by sibling calls in the same batch are
    /// preserved: only the checked call's own leases are re-arbitrated,
    /// extended, or released on conflict.
    fn team_sightings(&mut self, calls: &[(String, String, Json)], is_recheck: bool) -> Vec<Sighting> {
        if !is_recheck {
            self.active_intents.release_all();
        }
        let registry = crate::team::state::registry();
        let mutates = calls.iter().any(|(_, name, _)| name == edit::NAME || name == write::NAME || name == bash::NAME);
        if !mutates || !registry.sharing() || !self.guards.watches(dove_agent_model::Detector::TeamOverlap) {
            return Vec::new();
        }
        let run_ctx = self.run_ctx.clone();
        let (progress, card) = (|_: &str| {}, |_: dove_agent_model::ToolCard| {});
        let mut seen = Vec::new();
        let mut acquired: Vec<(String, Arc<Team>, IntentClaim)> = Vec::new();
        for (id, name, args) in calls {
            if name != write::NAME && name != edit::NAME && name != bash::NAME {
                continue;
            }
            // An isolated agent edits its copy: previewed there, checked as
            // the same file of the shared tree.
            let args = match &run_ctx.paths {
                Some(paths) => paths.args_to_copy(args.clone()),
                None => args.clone(),
            };
            let cx = ToolCx {
                cwd: &run_ctx.cwd,
                call_id: id,
                item_id: "",
                agent: self.agent_name.as_deref(),
                abort: &self.abort,
                progress: &progress,
                card: &card,
                snapshots: &run_ctx.snapshots,
                ui: &*run_ctx.ui,
                spawner: None,
                artifacts_dir: &run_ctx.artifacts_dir,
                agent_dir: &run_ctx.agent_dir,
                env: &run_ctx.env,
                scratch: Some(&run_ctx.scratch),
                after: None,
                checks: &run_ctx.checks,
                commit_check: None,
                owns: &self.owns,
                owns_narrow: &self.owns_narrow,
            };
            let previews = match name.as_str() {
                write::NAME => write::preview(&args, &cx),
                edit::NAME => edit::preview(&args, &cx),
                bash::NAME => bash_team_previews(&args, &cx, run_ctx.paths.as_deref()),
                _ => Vec::new(),
            };
            let already_held = is_recheck && self.active_intents.has_call(id);
            let call_seen_before = seen.len();
            for preview in previews {
                let path = run_ctx.paths.as_ref().map_or_else(|| preview.path.clone(), |paths| paths.to_main(&preview.path));
                let Some((team, rel)) = registry.for_path(&path) else { continue };
                let seen_before = seen.len();
                for overlap in team.overlaps_content(&rel, preview.current.as_version(), preview.planned.as_version()) {
                    seen.extend(self.guards.behaviour.team.sighting(&overlap, id, preview.planned.is_absent()));
                }
                if already_held {
                    continue;
                }
                let line_range = match preview_line_range(&preview.current, &preview.planned) {
                    PreviewLines::NoChange => continue,
                    PreviewLines::WholeFile => None,
                    PreviewLines::Range(start, end) => Some((start, end)),
                };
                let repo = team.repo_identity();
                let claim = IntentClaim {
                    repo_fingerprint: repo.as_ref().map(RepoIdentity::fingerprint).unwrap_or_default(),
                    repo,
                    path: rel,
                    line_range,
                    peer_id: team.me().unwrap_or_else(|| "local".to_owned()),
                    agent: self
                        .flock
                        .as_ref()
                        .map(|member| member.wire_name())
                        .or_else(|| self.agent_name.as_deref().map(str::to_owned))
                        .unwrap_or_else(|| "Flock".to_owned()),
                    seq: team.next_intent_seq(),
                    ttl_ms: DEFAULT_INTENT_TTL_MS,
                };
                if seen.len() > seen_before {
                    // Already blocked by a WorkState overlap; report any winning
                    // intent conflict too without acquiring a new lease.
                    if let Some(winner) = team.intent_conflicts(&claim).into_iter().next() {
                        let person = team.person(&winner.peer_id);
                        seen.extend(self.guards.behaviour.team.intent_sighting(&winner, person.as_ref(), id));
                    }
                    continue;
                }
                match team.acquire_local_intent(claim.clone()) {
                    IntentDecision::Proceed => acquired.push((id.clone(), team, claim)),
                    IntentDecision::Yield { winner } => {
                        let person = team.person(&winner.peer_id);
                        if let Some(sighting) = self.guards.behaviour.team.intent_sighting(&winner, person.as_ref(), id) {
                            seen.push(sighting);
                        } else {
                            // Explicitly coordinated or user-allowed for this
                            // lease sequence: still broadcast our write intent.
                            team.register_local_intent(claim.clone());
                            acquired.push((id.clone(), team, claim));
                        }
                    }
                }
            }
            if already_held {
                for (team, claim) in self.active_intents.claims_for(id) {
                    if let Some(winner) = team.intent_conflicts(&claim).into_iter().next() {
                        let person = team.person(&winner.peer_id);
                        seen.extend(self.guards.behaviour.team.intent_sighting(&winner, person.as_ref(), id));
                    }
                }
                if seen.len() > call_seen_before {
                    self.active_intents.release_call(id);
                }
            }
        }
        if seen.is_empty() {
            if is_recheck {
                self.active_intents.extend_for_call(acquired);
            } else {
                self.active_intents.replace(acquired);
            }
        } else {
            for (_, team, claim) in acquired {
                team.release_local_intent(&claim.to_release());
            }
        }
        seen
    }

    /// Re-check Live Share overlaps immediately before starting a tool call
    /// (after any approval prompt or batch queue wait) to shrink the TOCTOU
    /// window between streaming and execution.
    pub(super) fn team_recheck_before_run(&mut self, id: &str, name: &str, args: &Json) -> Option<String> {
        if !self.guards.is_on() || !self.guards.watches(dove_agent_model::Detector::TeamOverlap) {
            return None;
        }
        let (target, target_args) = self.effective_call(name, args);
        let seen = self.team_sightings(&[(id.to_owned(), target, target_args)], true);
        (!seen.is_empty()).then(|| seen.into_iter().map(|sighting| sighting.detail).collect::<Vec<_>>().join("\n\n"))
    }

    /// Commit-time re-check passed into `ToolCx` so `edit` and `write` verify
    /// `Team::overlaps_content` and active pre-write intents immediately
    /// before mutating disk.
    pub(super) fn team_commit_checker(&self, call_id: String) -> Option<Arc<dyn Fn(&[edit::Preview]) -> Result<(), String> + Send + Sync>> {
        if !self.guards.is_on() || !self.guards.watches(dove_agent_model::Detector::TeamOverlap) {
            return None;
        }
        let coord = self.guards.behaviour.team.clone();
        let paths = self.run_ctx.paths.clone();
        let held_claims = self.active_intents.claims_for(&call_id);
        Some(Arc::new(move |previews: &[edit::Preview]| {
            let registry = crate::team::state::registry();
            if !registry.sharing() {
                return Ok(());
            }
            let mut details = Vec::new();
            for preview in previews {
                let path = paths.as_ref().map_or_else(|| preview.path.clone(), |paths| paths.to_main(&preview.path));
                let Some((team, rel)) = registry.for_path(&path) else { continue };
                for overlap in team.overlaps_content(&rel, preview.current.as_version(), preview.planned.as_version()) {
                    if let Some(sighting) = coord.sighting_shared(&overlap, &call_id, preview.planned.is_absent()) {
                        details.push(sighting.detail);
                    }
                }
                let norm_rel = normalize_intent_path(&rel);
                for (claim_team, claim) in &held_claims {
                    if claim_team.root() == team.root()
                        && normalize_intent_path(&claim.path) == norm_rel
                        && let Some(winner) = claim_team.intent_conflicts(claim).into_iter().next()
                    {
                        let person = claim_team.person(&winner.peer_id);
                        if let Some(sighting) = coord.intent_sighting_shared(&winner, person.as_ref(), &call_id) {
                            details.push(sighting.detail);
                        }
                    }
                }
            }
            if details.is_empty() { Ok(()) } else { Err(details.join("\n\n")) }
        }))
    }

    /// A dropped step: its cost counted, its shown calls marked as never
    /// run, what it cost and saved on the firings.
    fn drop_step(&mut self, model: &Model, message: &mut AssistantMessage, items: &[ItemId], firings: &mut [GuardFiring]) {
        self.active_intents.release_all();
        self.account_aside(model, message);
        self.fail_streamed_tools("Dropped by a guard before it ran.");
        let output = if message.usage.output > 0 {
            message.usage.output
        } else {
            message
                .content
                .iter()
                .map(|content| match content {
                    Content::Text { text, .. } => text.len() as u64,
                    Content::Thinking { thinking, .. } => thinking.len() as u64,
                    Content::ToolCall { arguments, .. } => arguments.to_string().len() as u64,
                    _ => 0,
                })
                .sum::<u64>()
                .div_ceil(4)
        };
        let call_tokens: u64 = message
            .content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCall { arguments, .. } => Some(arguments.to_string().len() as u64 / 4),
                _ => None,
            })
            .sum();
        for firing in firings {
            firing.dropped = Some(dropped(items.to_vec(), output));
            firing.tokens_wasted += output;
            // A call that never ran: it and the step undoing it are saved.
            firing.tokens_saved = (call_tokens > 0).then_some(call_tokens * 2);
        }
    }

    /// Judge guards whose filters passed: one light request per call,
    /// counted into the session's spend.
    fn ask_judges(&mut self, calls: &[(String, String, Json)]) {
        let asks = self.guards.judge_asks(calls);
        for ask in asks {
            let selector =
                ask.model.clone().or_else(|| self.shared.guards().settings.judge_model.clone()).unwrap_or_else(|| "@smol".to_owned());
            let model = self.shared.resolve_model_for(&selector, self.model.as_ref()).map(|(model, _)| model);
            let Some(model) = model.or_else(|| self.model.clone()) else { continue };
            let auth = match self.auth(&model) {
                Ok(auth) => auth,
                Err(error) => {
                    log::warn!("guard judge: {error}");
                    continue;
                }
            };
            let options = StreamOptions { max_tokens: Some(judge::MAX_TOKENS), abort: self.abort.clone(), ..StreamOptions::default() };
            let request = judge::request(&ask.rule, &ask.tool, &ask.args);
            let Some(replies) = self.complete_all(&model, vec![(request, options)], &auth, None) else { return };
            let Some(reply) = replies.into_iter().next() else { continue };
            if matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted) {
                continue;
            }
            if let Some(reason) = judge::verdict(&text_of(&reply.content)) {
                self.guards.judged(&ask, reason, reply.usage.cost.total);
            }
            self.emit_usage(None);
        }
    }

    /// What a response cost: spend velocity (against its budget, when it
    /// has one), output spikes (none for a response that writes files).
    pub(super) fn guard_spent(&mut self, message: &AssistantMessage) {
        if !self.guards.is_on() {
            return;
        }
        let budget = self.spend_budget();
        let writes = message.content.iter().any(|content| matches!(content, Content::ToolCall { name, .. } if behaviour::writes(name)));
        let (cost, output) = (message.usage.cost.total, message.usage.output);
        let seen = self.guards.behaviour.spent(std::time::Instant::now(), cost, output, writes, budget);
        self.guards.sightings(seen);
    }

    /// The budget this agent spends against: its own per task (a flow
    /// copy's, as the user last raised it), else its flow run's.
    fn spend_budget(&self) -> Option<f64> {
        let run = self.flow_run.as_ref();
        let task = match (self.task_budget, &self.node, run) {
            (Some(own), Some(node), Some(run)) if self.child.is_some() => Some(run.budget().task_limit(node, own)),
            _ => None,
        };
        task.or_else(|| run.and_then(|run| run.budget().limit()))
    }

    /// After a step: its calls' results (`results`, `None` when it made
    /// none). Nudges ride on the results (or follow a reply as a
    /// correction); a pause asks before the next request.
    pub(super) fn guard_after(&mut self, results: Option<&mut Vec<ToolResultMessage>>) -> After {
        self.active_intents.release_all();
        let ran = std::mem::take(&mut self.ran_calls);
        if !self.guards.is_on() {
            return After { stop: false, correction: None };
        }
        if results.is_some() {
            let records: Vec<Ran> = ran
                .iter()
                .map(|call| Ran {
                    id: &call.id,
                    name: &call.name,
                    args: &call.args,
                    is_error: call.is_error,
                    output: &call.output,
                    diffs: call.diffs.iter().collect(),
                    plan: call.plan,
                })
                .collect();
            let seen = self.guards.behaviour.after(&records);
            self.guards.sightings(seen);
        }
        let items: HashMap<String, ItemId> = ran.iter().map(|call| (call.id.clone(), call.item.clone())).collect();
        let item_of = move |id: &str| items.get(id).cloned();
        let act = self.guards.decide(false, &item_of);
        let nudges = self.guards.take_nudges();
        let mut correction: Option<String> = None;
        let mut stop = false;
        match results {
            Some(results) => {
                for (call, firing, text) in nudges {
                    let at = call
                        .as_deref()
                        .and_then(|id| results.iter().position(|result| result.tool_call_id == id))
                        .or(results.len().checked_sub(1));
                    if let Some(at) = at {
                        results[at].content.push(Content::Text { text, text_signature: None });
                    }
                    self.guard_emit(&firing);
                }
            }
            None => {
                for (_, firing, text) in nudges {
                    correction.get_or_insert_with(String::new).push_str(&text);
                    self.guard_emit(&firing);
                }
            }
        }
        if let Act::Pause { firing, sighting } = act {
            // The same failure while it keeps changing a file: "Looks stuck"
            // asks instead (sheet 151912), and "3 more tries" holds it off.
            let stuck = sighting
                .as_ref()
                .filter(|seen| seen.detector == dove_agent_model::Detector::SameFailure && self.can_pause())
                .and_then(|_| self.stuck.standing());
            match stuck {
                Some(_) if self.stuck.holding() => {}
                Some((file, edits, line)) => stop = self.stuck_pause(&file, edits, &line),
                None => match self.guard_pause(firing, sighting, false) {
                    Answered::Go => {}
                    Answered::Correct(text) => correction.get_or_insert_with(String::new).push_str(&text),
                    Answered::Stop => stop = true,
                },
            }
        }
        After { stop, correction }
    }

    /// Hold everything and ask the user: Continue / Change approach / Stop.
    /// In [`GuardPauseMode::AutoContinue`], continues on its own once the
    /// timeout passes with no answer.
    /// `held`: the paused step hasn't run (it is dropped unless it goes on).
    fn guard_pause(&mut self, mut firing: GuardFiring, sighting: Option<Sighting>, held: bool) -> Answered {
        self.approvals_requested += 1;
        let id: Arc<str> = match &self.agent_name {
            Some(name) => format!("{name}-guard-{}", self.approvals_requested).into(),
            None => format!("guard-{}", self.approvals_requested).into(),
        };
        firing.pause = Some(id.clone());
        let auto_timeout = (self.guards.pause_mode() == GuardPauseMode::AutoContinue).then(|| {
            let duration =
                self.shared.hooks.guard_auto_continue.unwrap_or_else(|| Duration::from_secs(u64::from(self.guards.pause_timeout_secs())));
            let secs = if duration.is_zero() { 0 } else { duration.as_secs().max(1).min(u64::from(u32::MAX)) as u32 };
            (duration, secs)
        });
        let deadline = auto_timeout.map(|(duration, _)| Instant::now() + duration);
        let expires_at =
            auto_timeout.map(|(duration, _)| crate::agent_loop::now_ms().saturating_add(duration.as_millis().min(i64::MAX as u128) as i64));
        let (title, detail) = pause_question(&firing, self.agent_name.as_deref());
        let option = |id: &str, label: &str, kind| ApprovalOption { id: id.into(), label: label.into(), kind };
        let approval = Approval {
            id: id.clone(),
            title,
            detail: Some(detail),
            tool: firing.tool.clone(),
            request: None,
            expires_at,
            options: vec![
                option(GUARD_CONTINUE, "Continue", ApprovalKind::AllowOnce),
                option(GUARD_CHANGE, "Change approach", ApprovalKind::Choice),
                option(GUARD_STOP, "Stop", ApprovalKind::RejectOnce),
            ],
        };
        self.guard_emit(&firing);
        let relayed = match (&self.desk, self.headless) {
            (Some(desk), true) => {
                (self.emit)(Event::ApprovalRequested(approval.clone()));
                desk.request(approval, self.tx.clone());
                true
            }
            (None, true) => {
                if auto_timeout.is_some() {
                    self.notice(
                        NoticeLevel::Warning,
                        format!("Guard “{}” paused ({}): continued automatically (no one to ask).", firing.name, firing.summary),
                    );
                    return self.guard_answered(firing, sighting, GuardAnswer::Continue, Some(0), held);
                }
                // Nobody can answer in Wait mode: never spend on silently.
                self.notice(NoticeLevel::Warning, format!("Stopped by guard “{}”: {} (no one to ask).", firing.name, firing.summary));
                return self.guard_answered(firing, sighting, GuardAnswer::Stop, None, held);
            }
            _ => {
                (self.emit)(Event::ApprovalRequested(approval));
                false
            }
        };
        self.set_status(Status::NeedsYou);
        let mut auto_continued = None;
        let answer = loop {
            if self.abort.is_aborted() || self.closed {
                break GuardAnswer::Stop;
            }
            if let Some(at) = self.guard_answers.iter().position(|(approval, _)| *approval == id) {
                break self.guard_answers.remove(at).expect("found").1;
            }
            if let Some(at) = self.answers.iter().position(|(approval, _)| *approval == id) {
                let (_, option) = self.answers.remove(at).expect("found");
                break match &*option {
                    GUARD_CONTINUE => GuardAnswer::Continue,
                    GUARD_CHANGE => GuardAnswer::ChangeApproach(String::new()),
                    _ => GuardAnswer::Stop,
                };
            }
            // A message sent meanwhile answers it, and is delivered as itself
            // after the correction that says so.
            if !self.steering.is_empty() {
                break GuardAnswer::Message;
            }
            if deadline.is_some_and(|at| Instant::now() >= at) {
                auto_continued = auto_timeout.map(|(_, secs)| secs);
                break GuardAnswer::Continue;
            }
            match self.next(deadline) {
                Some(message) => self.background(message),
                None if deadline.is_some_and(|at| Instant::now() >= at) => {
                    auto_continued = auto_timeout.map(|(_, secs)| secs);
                    break GuardAnswer::Continue;
                }
                None => {}
            }
        };
        // A relayed request still queued (the turn was stopped) is taken back.
        if relayed && let Some(desk) = &self.desk {
            desk.withdraw(&id);
        }
        (self.emit)(Event::ApprovalResolved { id });
        if !self.abort.is_aborted() {
            self.set_status(Status::Working);
        }
        self.guard_answered(firing, sighting, answer, auto_continued, held)
    }

    /// Record the answer on the firing (shown again, saved) and in the
    /// guard's state; a change of approach, or a message that answered it,
    /// becomes the correction text.
    fn guard_answered(
        &mut self,
        mut firing: GuardFiring,
        sighting: Option<Sighting>,
        answer: GuardAnswer,
        auto_continued_secs: Option<u32>,
        held: bool,
    ) -> Answered {
        self.guards.answered(&firing, sighting.as_ref(), &answer);
        let answered = match &answer {
            GuardAnswer::Continue => Answered::Go,
            GuardAnswer::ChangeApproach(text) => Answered::Correct(user_direction(&firing, text)),
            GuardAnswer::Message => Answered::Correct(message_answer(&firing, held)),
            GuardAnswer::Stop => Answered::Stop,
        };
        if let Answered::Correct(direction) = &answered {
            firing.message = direction.clone();
        }
        firing.answer = Some(answer);
        firing.auto_continued_secs = auto_continued_secs;
        if firing.response == GuardResponse::Pause {
            self.guard_emit(&firing);
        }
        answered
    }
}

/// What the turn does once a guard's pause is answered.
enum Answered {
    /// The step goes on as it was.
    Go,
    /// The correction to add (the held step is dropped).
    Correct(String),
    /// The turn ends.
    Stop,
}

/// The guards of an agent before it is set up.
pub(super) fn no_guards(agent_dir: std::path::PathBuf) -> Guards {
    Guards::off(agent_dir)
}

enum PreviewLines {
    NoChange,
    WholeFile,
    Range(usize, usize),
}

/// 0-based half-open line range changed between `current` and `planned`.
fn preview_line_range(current: &edit::PreviewContent, planned: &edit::PreviewContent) -> PreviewLines {
    use edit::PreviewContent;
    match (current, planned) {
        (PreviewContent::Text(old), PreviewContent::Text(new)) => {
            if old == new {
                return PreviewLines::NoChange;
            }
            if old.is_empty() {
                return PreviewLines::WholeFile;
            }
            let diff = dove_diff::Diff::new(old, new, &dove_diff::DiffOptions::default());
            if !diff.has_changes() {
                return PreviewLines::NoChange;
            }
            let mut start = usize::MAX;
            let mut end = 0usize;
            for block in diff.blocks() {
                start = start.min(block.old.start);
                end = end.max(block.old.end.max(block.old.start.saturating_add(1)));
            }
            if start == usize::MAX { PreviewLines::WholeFile } else { PreviewLines::Range(start, end) }
        }
        (PreviewContent::Absent, PreviewContent::Absent) => PreviewLines::NoChange,
        (PreviewContent::Opaque(a), PreviewContent::Opaque(b)) if a == b => PreviewLines::NoChange,
        _ => PreviewLines::WholeFile,
    }
}

/// Synthesize whole-file [`edit::Preview`]s for paths mutated by a `bash`
/// call (including directories and globs expanded against teammate-touched
/// files in shared repositories).
fn bash_team_previews(args: &Json, cx: &ToolCx, paths: Option<&crate::subagent::isolation::PathMap>) -> Vec<edit::Preview> {
    use crate::tools::{
        bash::{MutationKind, mutated_targets},
        edit::{Preview, PreviewContent},
        util,
    };
    let registry = crate::team::state::registry();
    let mut previews = Vec::new();
    let read_current = |abs: &std::path::Path| match util::read_bytes(abs) {
        Ok(bytes) => PreviewContent::from_bytes(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PreviewContent::Absent,
        Err(_) => PreviewContent::Absent,
    };
    for mutated in mutated_targets(args, cx) {
        let planned = match mutated.kind {
            MutationKind::Delete => PreviewContent::Absent,
            MutationKind::Write => PreviewContent::Unknown,
        };
        let main_path = paths.map_or_else(|| mutated.path.clone(), |paths| paths.to_main(&mutated.path));
        let raw_text = main_path.to_string_lossy();
        let has_glob = raw_text.contains('*') || raw_text.contains('?') || raw_text.contains('[');
        if has_glob || mutated.path.is_dir() {
            let Some((team, rel_pattern)) =
                registry.for_path(&main_path).or_else(|| registry.team(&main_path).map(|team| (team, String::new())))
            else {
                continue;
            };
            let matcher = has_glob.then(|| globset::Glob::new(&rel_pattern).ok().map(|g| g.compile_matcher())).flatten();
            let prefix = format!("{}/", rel_pattern.trim_end_matches('/'));
            let mut matched = Vec::new();
            for teammate in team.teammates() {
                let Some(work) = teammate.work else { continue };
                for file in &work.files {
                    for candidate in std::iter::once(file.path.as_str()).chain(file.old_path.as_deref()) {
                        let hits = if let Some(matcher) = &matcher {
                            matcher.is_match(candidate)
                        } else {
                            rel_pattern.is_empty() || candidate == rel_pattern || candidate.starts_with(&prefix)
                        };
                        if hits && !matched.iter().any(|seen: &String| seen == candidate) {
                            matched.push(candidate.to_owned());
                        }
                    }
                }
            }
            for rel in matched {
                let target_main = team.root().join(&rel);
                let target_local = match paths {
                    Some(paths) => target_main.strip_prefix(&paths.main).map_or_else(|_| target_main.clone(), |r| paths.copy.join(r)),
                    None => target_main,
                };
                previews.push(Preview { current: read_current(&target_local), planned: planned.clone(), path: target_local });
            }
        } else {
            let current = match util::read_bytes(&mutated.path) {
                Ok(bytes) => PreviewContent::from_bytes(&bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => PreviewContent::Absent,
                Err(_) => continue,
            };
            previews.push(Preview { path: mutated.path, current, planned });
        }
    }
    previews
}
