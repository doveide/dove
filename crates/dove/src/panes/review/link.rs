//! The agent link: a review's messages delivered to agents, and what the
//! agents do with them read back into the threads.
//!
//! # Delivery
//!
//! A message goes to the agent its threads are addressed to ([`Route`]):
//! - an agent with a session of its own (the lead of a Flock run): a prompt
//!   while it is idle, a steer while it works ([`AgentSession::prompt`],
//!   [`AgentSession::steer`]);
//! - a Flock worker, through its lead: posted to it on the bus as the lead
//!   while it runs (it reads it at its next step); once it has finished,
//!   the lead is asked to revive it with the review as its task (`task`
//!   with `resume`), so the worker that made the change answers it;
//! - a new session ([`NEW_SESSION`]): Flock starts in the project's folder.
//!
//! # Following
//!
//! Each message about threads is a [`Flight`] until the agent's turn on it
//! is over. Its first tool call or reply after the message makes the
//! threads "working". Whatever it writes afterwards (its replies, and for a
//! worker the result it posts) is read for answers ([`parse_replies`]):
//! each answer goes into its thread, which is then "to check". The edits it
//! makes meanwhile name the threads of the flight on the file they change
//! (see `ReviewThreads::answering`), so the follow-up edits are linked and
//! the anchors follow the code. When the turn ends, a thread it did not
//! answer by id gets the agent's last words, so no answer is left only in
//! the transcript.
//!
//! # Findings
//!
//! A reviewer agent's result, posted to the lead of the session whose
//! change this is, becomes finding threads ([`ReviewerReport`]).

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{AgentInfo, Attachment, Command, Item, MessageKind, Status, ToolStatus};
use dove_review::{Agent, Author, Outgoing, Review, ReviewerReport, ThreadId, ThreadState, parse_replies};
use gpui_kit::*;

use super::{ReviewDoc, ReviewEvent, ReviewThreads, now};
use crate::{
    agents::{AgentSession, AgentSessionEvent, AgentStore, is_running},
    changes::Who,
    chrome::agent_stack::is_flock,
};

/// How long the review bar says a message is going out before it says it
/// went, when the agent has not shown it got it by then.
const SENDING_AT_MOST: Duration = Duration::from_secs(3);

/// The id a review gives a Flock session that starts for it. Reviews saved
/// before dove ran only Flock say `new:<agent kind>`; they get Flock too.
pub(crate) const NEW_SESSION: &str = "new";

/// The id a review gives agent `name` of `session`: its lead (under the
/// session's own name) or one of its Flock workers. A saved session is
/// named by its id, so a saved review finds it again after a restart.
pub(crate) fn agent_id(session: &Entity<AgentSession>, name: &str, cx: &App) -> String {
    match session.read(cx).session_id() {
        Some(id) => format!("session:{id}:{name}"),
        None => format!("entity:{}:{name}", session.entity_id().as_u64()),
    }
}

/// The names of `session`'s Flock workers, running or not.
fn worker_names(session: &AgentSession) -> Vec<Arc<str>> {
    let mut names: Vec<Arc<str>> = session.subagents().iter().map(|agent| Arc::from(agent.name.as_str())).collect();
    for edit in session.worker_edits() {
        if !names.contains(&edit.agent) {
            names.push(edit.agent.clone());
        }
    }
    names
}

/// Whose a comment on a file of `who`'s change is, by name: the agent
/// whose change it is; for everyone's change the worker that edited the
/// file last (`edited_by`: the agents that edited it, in order), else the
/// lead.
pub(crate) fn author_of<'a>(who: &'a Who, edited_by: &'a [Arc<str>], lead: &'a str) -> &'a str {
    match who {
        Who::Worker(name) => name,
        Who::Lead => lead,
        Who::Everyone => edited_by.iter().rev().find(|agent| ***agent != *lead).map_or(lead, |agent| &**agent),
    }
}

/// How a message reaches an agent.
#[derive(Clone)]
pub(super) enum Route {
    /// A session of its own.
    Session(Entity<AgentSession>),
    /// A Flock worker, through its lead.
    Worker { lead: Entity<AgentSession>, name: Arc<str> },
    /// An agent with no session yet.
    New(AgentInfo),
}

/// What the lead of a Flock run is asked when the worker a review is for
/// has finished: revive it with the review.
pub(crate) fn revive_request(worker: &str, review: &str) -> String {
    format!(
        "The user reviewed @{worker}'s change. Send the review back to @{worker}: call `task` with `resume: \"{worker}\"` and the \
         review below, word for word, as its task. Don't fix it yourself.\n\n{review}"
    )
}

/// What the lead of a Flock run is asked when the worker a message is for
/// has finished: revive it with the message.
pub(crate) fn pass_on_request(worker: &str, message: &str) -> String {
    format!(
        "The user has a message for @{worker} about its change. Pass it on to @{worker}: call `task` with `resume: \"{worker}\"` and \
         the message below, word for word, as its task. Don't answer it yourself.\n\n{message}"
    )
}

/// Send `text` to Flock worker `worker` through its `lead`: posted to it on
/// the bus as the lead while it runs (it reads it at its next step); once
/// it has finished, the lead is asked to revive it (`revive` words that
/// request from the worker's name and the text).
pub(crate) fn send_to_worker(lead: &Entity<AgentSession>, worker: &Arc<str>, text: String, attachments: Vec<Attachment>, revive: fn(&str, &str) -> String, cx: &mut App) {
    let running = lead.read(cx).subagents().iter().any(|agent| *agent.name == **worker && is_running(&agent.status));
    lead.update(cx, |lead, cx| {
        if running {
            lead.command(Command::Message { to: worker.clone(), text, attachments }, cx);
        } else {
            let ask = revive(worker, &text);
            if lead.is_working() {
                lead.steer(ask, attachments, cx);
            } else {
                lead.prompt(ask, attachments, cx);
            }
        }
    });
}

/// What a finished Flock agent posted: the output inside its report,
/// or the message as it is.
pub(crate) fn result_output(body: &str) -> &str {
    match (body.find("<output>"), body.rfind("</output>")) {
        (Some(start), Some(end)) if start + "<output>".len() <= end => body[start + "<output>".len()..end].trim(),
        _ => body.trim(),
    }
}

/// A message about threads, from the moment it goes out until the agent's
/// turn on it is over.
pub(super) struct Flight {
    pub agent: Agent,
    pub threads: Vec<ThreadId>,
    /// Threads the agent answered by id.
    answered: HashSet<ThreadId>,
    /// Where the agent's work shows: its own session, or a worker's
    /// transcript.
    pub watch: Entity<AgentSession>,
    /// For a worker: its lead (where the results it posts arrive) and its
    /// name.
    pub worker: Option<(Entity<AgentSession>, Arc<str>)>,
    /// The message as the session shows it, until it is found there (it
    /// may wait in the session's queue).
    prompt: Option<String>,
    /// The first item of the watched transcript that came after the
    /// message.
    since: Option<usize>,
    /// Items before this were read for answers.
    read: usize,
    /// The lead's messages before this were read for the worker's posts.
    messages: usize,
    pub sent: Instant,
    /// When the agent started on it.
    pub working: Option<Instant>,
    /// Whether the agent showed it got the message.
    acknowledged: bool,
    _subscriptions: Vec<Subscription>,
}

impl Flight {
    /// What following the agent takes: what it does wakes the review.
    fn subscriptions(watch: &Entity<AgentSession>, worker: Option<&(Entity<AgentSession>, Arc<str>)>, cx: &mut Context<ReviewDoc>) -> Vec<Subscription> {
        let mut subscriptions = vec![cx.subscribe(watch, |this, _, _: &AgentSessionEvent, cx| this.follow_flights(cx))];
        if let Some((lead, _)) = worker {
            subscriptions.push(cx.subscribe(lead, |this, _, event: &AgentSessionEvent, cx| {
                if matches!(event, AgentSessionEvent::Message(_) | AgentSessionEvent::StatusChanged) {
                    this.follow_flights(cx);
                }
            }));
        }
        subscriptions
    }

    /// Whether the review bar still says the message is going out.
    pub fn sending(&self) -> bool {
        !self.acknowledged && self.sent.elapsed() < SENDING_AT_MOST
    }

    /// What the agent is doing now, in a few words, for a working card.
    pub fn activity(&self, cx: &App) -> Option<String> {
        let watch = self.watch.read(cx);
        let since = self.since?;
        let items = watch.items().get(since..)?;
        items.iter().rev().find_map(|item| match item {
            Item::Tool(call) if matches!(call.status, ToolStatus::Pending | ToolStatus::Running) => Some(lowercase_first(&call.title)),
            Item::Tool(_) => None,
            Item::Assistant { .. } => Some("writing".to_string()),
            Item::Thinking { .. } => Some("thinking".to_string()),
            _ => None,
        })
    }

    /// Whether this flight's agent can be stopped from a card: one with a
    /// session of its own. A worker is stopped by its lead.
    pub fn stoppable(&self) -> bool {
        self.worker.is_none()
    }
}

fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// How many of each session's messages the user was told a reviewer's
/// findings of.
#[derive(Default)]
struct FindingsTold(HashMap<EntityId, usize>);

impl Global for FindingsTold {}

/// What following a flight found this time.
#[derive(Default)]
struct Found {
    started: bool,
    texts: Vec<String>,
    /// The turn is over: the answers not given by id get these words.
    over: Option<Option<String>>,
}

impl ReviewDoc {
    /// How to reach `agent`.
    pub(super) fn route(&self, agent: &Agent, cx: &App) -> Option<Route> {
        if let Some(session) = self.started.get(&agent.id) {
            return Some(Route::Session(session.clone()));
        }
        if agent.id == NEW_SESSION || agent.id.starts_with("new:") {
            return AgentStore::read_global(cx).startable().cloned().map(Route::New);
        }
        // The session whose change this is, then every other one.
        let of = |session: &Entity<AgentSession>| {
            let read = session.read(cx);
            if agent_id(session, &read.info().name, cx) == agent.id {
                return Some(Route::Session(session.clone()));
            }
            worker_names(read).into_iter().find(|name| agent_id(session, name, cx) == agent.id).map(|name| Route::Worker { lead: session.clone(), name })
        };
        self.session.as_ref().and_then(of).or_else(|| AgentStore::read_global(cx).sessions().iter().find_map(of))
    }

    /// Whether a message to `agent` can go now, and if not, why.
    pub fn reachable(&self, agent: &Agent, cx: &App) -> Result<(), SharedString> {
        match self.route(agent, cx) {
            None => Err(format!("{} can't be reached: its session is no longer open.", agent.name).into()),
            Some(Route::Session(session) | Route::Worker { lead: session, .. }) if !session.read(cx).is_live() => Err(format!("{}'s session has ended.", agent.name).into()),
            Some(_) => Ok(()),
        }
    }

    /// Deliver `message`, `attachments` with it (a reply's). With `follow`,
    /// the agent's answers to its threads are read back into them. An
    /// error says why it could not go.
    pub fn deliver(&mut self, message: Outgoing, follow: bool, attachments: Vec<Attachment>, cx: &mut Context<Self>) -> Result<(), SharedString> {
        let name = message.to.name.clone();
        let route = self.route(&message.to, cx).ok_or_else(|| SharedString::from(format!("{name} can't be reached: its session is no longer open.")))?;
        let text = message.text.clone();
        let (watch, worker, prompt) = match route {
            Route::Session(session) => {
                if !session.read(cx).is_live() {
                    return Err(format!("{name}'s session has ended.").into());
                }
                session.update(cx, |session, cx| {
                    if session.is_working() {
                        session.steer(text.clone(), attachments, cx);
                    } else {
                        session.prompt(text.clone(), attachments, cx);
                    }
                });
                (session, None, Some(text.trim_end().to_string()))
            }
            Route::Worker { lead, name: worker } => {
                if !lead.read(cx).is_live() {
                    return Err(format!("The session {worker} ran in has ended.").into());
                }
                send_to_worker(&lead, &worker, text.clone(), attachments, revive_request, cx);
                let watch = lead.update(cx, |lead, cx| lead.watch_worker(&worker, cx));
                (watch, Some((lead, worker)), None)
            }
            Route::New(info) => {
                let session = AgentStore::global(cx).update(cx, |store, cx| store.start(&info, self.root.clone(), cx));
                session.update(cx, |session, cx| session.prompt(text.clone(), attachments, cx));
                self.started.insert(message.to.id.clone(), session.clone());
                (session, None, Some(text.trim_end().to_string()))
            }
        };
        if follow && !message.threads.is_empty() {
            let subscriptions = Flight::subscriptions(&watch, worker.as_ref(), cx);
            let messages = worker.as_ref().map_or(0, |(lead, _)| lead.read(cx).messages().len());
            self.flights.push(Flight {
                agent: message.to.clone(),
                threads: message.threads.clone(),
                answered: HashSet::new(),
                watch,
                worker,
                prompt,
                // A worker's transcript may still be loading for watching: its
                // items count from where it stands once it is in place.
                since: None,
                read: 0,
                messages,
                sent: Instant::now(),
                working: None,
                acknowledged: false,
                _subscriptions: subscriptions,
            });
            // The bar says "sending" for a moment at most.
            self.sending_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SENDING_AT_MOST).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
            self.hold_while_answering(cx);
            self.follow_flights(cx);
        }
        Ok(())
    }

    /// The flight following thread `id`, if one does.
    pub(super) fn flight_of(&self, id: ThreadId) -> Option<&Flight> {
        self.flights.iter().rev().find(|flight| flight.threads.contains(&id))
    }

    /// Nothing waits for an answer on thread `id` any more; a review with
    /// no message left out is not held for one.
    pub fn unfollow(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        for flight in &mut self.flights {
            flight.threads.retain(|thread| *thread != id);
        }
        self.flights.retain(|flight| !flight.threads.is_empty());
        self.hold_while_answering(cx);
    }

    /// The threads of `path` the agents are answering now: what an edit to
    /// that file names.
    pub(super) fn answering(&self, path: &str) -> Vec<ThreadId> {
        let mut ids: Vec<ThreadId> = Vec::new();
        for flight in &self.flights {
            for &id in &flight.threads {
                let on_path = self.review.thread(id).is_some_and(|thread| thread.anchor.path == path && !thread.state.is_closed());
                if on_path && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids
    }

    /// Read what the agents did since their messages went out.
    pub(super) fn follow_flights(&mut self, cx: &mut Context<Self>) {
        let mut found: Vec<Found> = Vec::with_capacity(self.flights.len());
        for flight in &mut self.flights {
            found.push(Self::follow(flight, cx));
        }
        let mut changed = false;
        let mut done = Vec::new();
        for (ix, found) in found.into_iter().enumerate() {
            let (agent, threads) = (self.flights[ix].agent.clone(), self.flights[ix].threads.clone());
            if found.started {
                for &id in &threads {
                    changed |= Arc::make_mut(&mut self.review).agent_started(id).is_ok();
                }
            }
            for text in &found.texts {
                let asked: Vec<ThreadId> = threads.iter().copied().filter(|id| !self.flights[ix].answered.contains(id)).collect();
                for (id, body) in parse_replies(text, &asked) {
                    if Arc::make_mut(&mut self.review).agent_replied(id, &agent, body, now(), &[]).is_ok() {
                        self.flights[ix].answered.insert(id);
                        changed = true;
                    }
                }
            }
            if let Some(last) = found.over {
                for &id in &threads {
                    if self.flights[ix].answered.contains(&id) {
                        continue;
                    }
                    let state = self.review.thread(id).map(|thread| thread.state);
                    match (&last, state) {
                        (Some(last), Some(ThreadState::Open | ThreadState::Working | ThreadState::ToCheck)) => {
                            changed |= Arc::make_mut(&mut self.review).agent_replied(id, &agent, last.clone(), now(), &[]).is_ok();
                        }
                        (None, Some(ThreadState::Working)) => changed |= Arc::make_mut(&mut self.review).stop(id).is_ok(),
                        _ => {}
                    }
                }
                done.push(ix);
            }
        }
        for ix in done.into_iter().rev() {
            self.flights.remove(ix);
        }
        self.hold_while_answering(cx);
        if changed {
            self.touched(cx);
        } else {
            cx.notify();
        }
    }

    /// Follow one flight: whether the agent started, the words it wrote
    /// that are complete, and whether its turn is over.
    fn follow(flight: &mut Flight, cx: &App) -> Found {
        let mut found = Found::default();
        let watch = flight.watch.read(cx);
        let items = watch.items();
        if flight.since.is_none()
            && let Some(prompt) = &flight.prompt
        {
            // The message shows as a user item once it has gone out of the
            // session's queue.
            let at = items.iter().rposition(|item| matches!(item, Item::User { text, .. } if text.trim_end() == prompt.as_str()));
            if let Some(at) = at {
                flight.since = Some(at + 1);
                flight.read = at + 1;
            }
        }
        if flight.since.is_none()
            && let Some((lead, name)) = &flight.worker
            && !lead.read(cx).worker_loading(name)
        {
            flight.since = Some(items.len());
            flight.read = items.len();
        }
        // The session the agent works in (a worker's: its lead's) is gone:
        // nothing more comes, whether or not the message went out.
        let gone = !flight.worker.as_ref().map_or(&flight.watch, |(lead, _)| lead).read(cx).is_live();
        let ended = gone || matches!(watch.status(), Status::Failed(_) | Status::Exited);
        let Some(since) = flight.since.map(|since| since.min(items.len())) else {
            if ended {
                found.over = Some(None);
            }
            return found;
        };
        flight.read = flight.read.clamp(since, items.len());
        let busy = watch.is_busy();
        let active = items[since..].iter().any(|item| match item {
            Item::Tool(_) => true,
            Item::Assistant { text, .. } => !text.trim().is_empty(),
            _ => false,
        });
        if busy || active {
            flight.acknowledged = true;
        }
        if active && flight.working.is_none() {
            flight.working = Some(Instant::now());
            found.started = true;
        }
        // An assistant item is complete once another follows it, or the
        // turn is over.
        let complete = if busy { items.len().saturating_sub(1) } else { items.len() };
        for item in &items[flight.read..complete.max(flight.read)] {
            if let Item::Assistant { text, .. } = item {
                found.texts.push(text.clone());
            }
        }
        flight.read = complete.max(flight.read);
        let mut last_post = None;
        if let Some((lead, name)) = &flight.worker {
            let messages = lead.read(cx).messages();
            for message in messages.get(flight.messages..).unwrap_or_default() {
                if *message.from == **name && matches!(message.kind, MessageKind::Result | MessageKind::Message) {
                    let output = result_output(&message.body).to_string();
                    found.texts.push(output.clone());
                    last_post = Some(output);
                }
            }
            flight.messages = messages.len();
        }
        if (flight.working.is_some() && !busy) || ended {
            let last = last_post.or_else(|| {
                items[since..].iter().rev().find_map(|item| match item {
                    Item::Assistant { text, .. } if !text.trim().is_empty() => Some(text.trim().to_string()),
                    _ => None,
                })
            });
            found.over = Some(last.filter(|_| flight.working.is_some()));
        }
        found
    }

    /// Stop the agent working on thread `id`: its turn is cancelled and
    /// the threads it was on are open again.
    pub fn stop_agent(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let Some(ix) = self.flights.iter().rposition(|flight| flight.threads.contains(&id)) else {
            return;
        };
        let flight = self.flights.remove(ix);
        if flight.stoppable() {
            flight.watch.update(cx, |session, cx| session.cancel(cx));
        }
        let review = Arc::make_mut(&mut self.review);
        for id in flight.threads {
            let _ = review.stop(id);
        }
        self.hold_while_answering(cx);
        self.touched(cx);
    }
}

impl ReviewThreads {
    /// Whether `author` is one of Flock's agents, drawn with its logo: a
    /// Flock session started for the review, Flock's lead, or any agent of
    /// this change's session when that runs Flock (its lead and workers).
    /// Cheap enough for every frame: no route is looked up.
    pub(super) fn is_flock_agent(&self, author: &Author, cx: &App) -> bool {
        let Author::Agent(agent) = author else { return false };
        agent.id == NEW_SESSION
            || agent.id.starts_with("new:")
            || agent.name == dove_agents::native::NAME
            || self.set.read(cx).agent_session().is_some_and(|(session, _)| is_flock(session.read(cx).info()))
    }


    /// Whether the bar's clock runs: a message is out and its turn is not
    /// over, or a thread is being worked on.
    fn clock_runs(&self, cx: &App) -> bool {
        !self.doc.read(cx).flights.is_empty() || self.review.threads().iter().any(|thread| thread.state == ThreadState::Working)
    }

    /// Keep the bar's timer going while an agent has a message: a repaint
    /// a second, and none once its turn is over.
    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        if !self.clock_runs(cx) {
            self.ticker = None;
            return;
        }
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(runs) = this.update(cx, |this, cx| {
                    cx.notify();
                    this.clock_runs(cx)
                }) else {
                    return;
                };
                if !runs {
                    let _ = this.update(cx, |this, _| this.ticker = None);
                    return;
                }
            }
        }));
    }

    /// The session whose change this is: where a reviewer's results arrive.
    pub(super) fn follow_findings(&mut self, cx: &mut Context<Self>) {
        let Some((session, _)) = self.set.read(cx).agent_session().map(|(session, who)| (session.clone(), who.clone())) else {
            return;
        };
        self.findings_read = 0;
        self._findings = Some(cx.subscribe(&session, |this, _, event: &AgentSessionEvent, cx| {
            if matches!(event, AgentSessionEvent::Message(_)) {
                this.read_findings(cx);
            }
        }));
        self.read_findings(cx);
    }

    /// Turn reviewer results posted since last time into finding threads.
    fn read_findings(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.set.read(cx).agent_session().map(|(session, _)| session.clone()) else {
            return;
        };
        let reports: Vec<(Agent, ReviewerReport)> = {
            let messages = session.read(cx).messages();
            let fresh = messages.get(self.findings_read..).unwrap_or_default();
            let reports = fresh
                .iter()
                .filter(|message| message.kind == MessageKind::Result)
                .filter_map(|message| Some((Agent::new(agent_id(&session, &message.from, cx), message.from.to_string()), ReviewerReport::from_result(&message.body)?)))
                .collect();
            self.findings_read = messages.len();
            reports
        };
        if reports.is_empty() {
            return;
        }
        let mut imported = 0;
        for (reviewer, report) in reports {
            // Already a thread (restored from the saved review, maybe since
            // moved off its line): the same reviewer's words.
            let seen = |review: &Review, known: &str, body: &str| {
                review.threads().iter().any(|thread| {
                    thread.anchor.path == known
                        && thread.comments.first().is_some_and(|comment| comment.body == body && matches!(&comment.author, Author::Agent(agent) if agent.name == reviewer.name))
                })
            };
            let found: Vec<(dove_review::Issue, String, String)> = report
                .issues
                .into_iter()
                .filter_map(|mut issue| {
                    let path = issue.location().0.to_string();
                    let known = self.known_path(&path)?;
                    issue.path = issue.path.replacen(&path, &known, 1);
                    let body = if issue.fix.trim().is_empty() { issue.problem.trim().to_string() } else { format!("{}\n\n{}", issue.problem.trim(), issue.fix.trim()) };
                    (!seen(&self.review, &known, &body)).then_some((issue, known, body))
                })
                .collect();
            if found.is_empty() {
                continue;
            }
            let edit = self.edit_count(cx);
            let texts = self.texts_now(cx);
            // Another view of this review may have read the same result a
            // moment ago: what counts is what the review holds now.
            let took = self.edit(cx, |review| {
                let issues: Vec<dove_review::Issue> = found.into_iter().filter(|(_, known, body)| !seen(review, known, body)).map(|(issue, ..)| issue).collect();
                let first = review.next_id();
                review.import_findings(&issues, &reviewer, first, now(), edit, |path| texts.iter().find(|(known, _)| known == path).map(|(_, text)| &**text))
            });
            match took {
                Ok(ids) => imported += ids.len(),
                Err(refused) => log::warn!("review: findings of {} not imported: {refused}", reviewer.name),
            }
        }
        if imported > 0 {
            // Said once for the session's results so far, however many of
            // its changes' reviews are open and took findings from them.
            let (session, read) = (session.entity_id(), self.findings_read);
            let told = cx.default_global::<FindingsTold>().0.insert(session, read);
            if told.is_none_or(|told| told < read) {
                let text = if imported == 1 { "A reviewer found 1 problem; it waits in the review.".to_string() } else { format!("A reviewer found {imported} problems; they wait in the review.") };
                cx.emit(ReviewEvent::Notice(text.into()));
            }
            self.changed(None, cx);
            let files: Vec<_> = self.ids.values().copied().collect();
            for file in files {
                self.sync_file(file, cx);
            }
        }
    }

    /// `path` as this change names its file, when the change has it: the
    /// same path, or one that ends with it (a reviewer may count from
    /// another folder).
    fn known_path(&self, path: &str) -> Option<String> {
        let path = path.trim().trim_start_matches("./").replace('\\', "/");
        if self.ids.contains_key(&path) {
            return Some(path);
        }
        self.ids.keys().find(|known| known.ends_with(&format!("/{path}")) || path.ends_with(&format!("/{known}"))).cloned()
    }

    /// The texts of the change's files as last read, by path.
    fn texts_now(&self, cx: &App) -> Vec<(String, Arc<str>)> {
        let set = self.set.read(cx);
        self.ids
            .iter()
            .filter_map(|(path, &file)| {
                let text = match &set.texts(file)?.new {
                    crate::changes::SideText::Text(text) => text.clone(),
                    _ => return None,
                };
                Some((path.clone(), text))
            })
            .chain(self.doc.read(cx).bases().iter().map(|(path, text)| (path.clone(), text.clone())))
            .collect()
    }

    /// Show the agent a thread went to, in its block.
    pub(super) fn watch_agent(&mut self, agent: &Agent, cx: &mut Context<Self>) {
        let session = match self.doc.read(cx).route(agent, cx) {
            Some(Route::Session(session)) | Some(Route::Worker { lead: session, .. }) => session,
            _ => return,
        };
        cx.emit(ReviewEvent::Watch(session));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_workers_post_is_read_for_its_output() {
        let result = "<agent-report from=\"Worker\" agent=\"worker\" status=\"done\" took=\"9s\">\n<output>\n[t5] Clamped it.\n</output>\n</agent-report>";
        assert_eq!(result_output(result), "[t5] Clamped it.");
        assert_eq!(result_output("  [t5] A plain message.\n"), "[t5] A plain message.");
        assert_eq!(parse_replies(result_output(result), &[ThreadId(5)]), [(ThreadId(5), "Clamped it.".to_string())]);
    }

    #[test]
    fn a_finished_worker_is_revived_with_the_review_word_for_word() {
        let review = "Review of your change: 1 comment. Reply in each thread, fix with edits.\n\n[t5] src/lib.rs:3\n> x\nClamp it.";
        let ask = revive_request("Worker", review);
        assert!(ask.contains("`task` with `resume: \"Worker\"`"), "{ask}");
        assert!(ask.ends_with(&format!("\n\n{review}")), "{ask}");
    }

    #[test]
    fn a_comment_goes_to_the_agent_that_made_the_change() {
        let (worker, other): (Arc<str>, Arc<str>) = ("Worker".into(), "Tester".into());
        let lead: Arc<str> = "Flock".into();
        // One agent's change: that agent, whoever else edited the file.
        let edited = [lead.clone(), worker.clone()];
        assert_eq!(author_of(&Who::Worker(other.clone()), &edited, "Flock"), "Tester");
        assert_eq!(author_of(&Who::Lead, &edited, "Flock"), "Flock");
        // Everyone's: the worker that edited the file last, else the lead.
        assert_eq!(author_of(&Who::Everyone, &edited, "Flock"), "Worker");
        assert_eq!(author_of(&Who::Everyone, &[worker.clone(), other.clone(), lead.clone()], "Flock"), "Tester");
        assert_eq!(author_of(&Who::Everyone, std::slice::from_ref(&lead), "Flock"), "Flock");
        assert_eq!(author_of(&Who::Everyone, &[], "Flock"), "Flock");
    }

    #[test]
    fn a_finished_worker_is_revived_with_a_message_word_for_word() {
        let message = "Why a clamp?\n\nLines 3-4 of `src/lib.rs`:\n\n```rust\nlet x = 1;\nlet y = 2;\n```\n";
        let ask = pass_on_request("Worker", message);
        assert!(ask.contains("`task` with `resume: \"Worker\"`"), "{ask}");
        assert!(ask.ends_with(&format!("\n\n{message}")), "{ask}");
    }
}
