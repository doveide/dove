//! Learned guards in the session (`guards::learn`): the lead notices the
//! user's corrections as they happen (a denied call and the words that came
//! with it, an edit thrown away before the next message, "don't …" about
//! what it just did, the same thing said twice) and a light model drafts a
//! guard from each on a thread of its own. The validated draft comes back
//! as [`Event::GuardSuggestion`]; saving it is always the user's click.

use std::{ops::ControlFlow, path::PathBuf, thread};

use dove_agent_model::{CorrectionKind, Diff, Event, GuardSuggestion, ItemId, SuggestionStatus};
use dove_llm::{AssistantMessage, StopReason, StreamEvent, StreamOptions, price};

use super::{Agent, Inbox, Log, model_id};
use crate::{
    guards::{
        learn::{self, Correction, DraftJob},
        replay::{Step, Transcript, Turn, turns_of},
    },
    session::EntryBody,
};

/// `custom_type` of a suggestion kept with its chat (shown again on resume).
pub(super) const SUGGESTION_ENTRY: &str = "dove_guard_suggestion";

/// What the lead remembers between the user's messages.
#[derive(Default)]
pub(super) struct Learner {
    /// The call the user denied last, and whether a steer denied it (then
    /// the steer is the reason, whatever it says).
    denied: Option<(String, bool)>,
    /// A steer arrived while an approval was pending (it denies it).
    pub steer_denied: bool,
    /// What the agent's edits changed since the user last wrote, and the
    /// call of each.
    edits: Vec<(Diff, String)>,
    /// What the user said in this session, for "the same thing twice".
    said: Vec<String>,
}

impl Agent {
    /// Whether this agent learns from corrections: the lead, with guards
    /// and learning on.
    fn learning(&self) -> bool {
        if self.child.is_some() || !matches!(self.log, Log::Store { .. }) {
            return false;
        }
        let book = self.shared.guards();
        book.settings.enabled && book.settings.learn
    }

    /// The user denied call `call`.
    pub(super) fn learn_denied(&mut self, call: &str) {
        let by_steer = std::mem::take(&mut self.learner.steer_denied);
        if self.learning() {
            self.learner.denied = Some((call.to_owned(), by_steer));
        }
    }

    /// Call `call` changed files.
    pub(super) fn learn_edits(&mut self, call: &str, diffs: &[Diff]) {
        if self.learning() {
            self.learner.edits.extend(diffs.iter().map(|diff| (diff.clone(), call.to_owned())));
        }
    }

    /// The user wrote `text` (transcript item `item`, where a suggestion
    /// from it shows): was it a correction?
    pub(super) fn learn_from_user(&mut self, text: &str, item: ItemId) {
        let denied = self.learner.denied.take();
        let edits = std::mem::take(&mut self.learner.edits);
        if !self.learning() {
            return;
        }
        let repeated = self.learner.said.iter().any(|earlier| learn::same_words(earlier, text));
        self.learner.said.push(text.to_owned());
        let Ok(branch) = self.log.branch() else { return };
        let mut turns = turns_of(&branch);
        // The message itself opened the last turn.
        turns.pop();
        let steers = learn::steers(text);
        let anchor = Some(item);
        let correction = denied
            .and_then(|(call, by_steer)| {
                let (turn, step) = find(&turns, |step| step.calls().any(|known| known.id == call))?;
                let target = learn::target(text, Some(&turns[turn].steps[step]));
                (by_steer || steers || target.is_some())
                    .then(|| self.correction(CorrectionKind::Denied, text, target, &turns, (turn, step), anchor.clone(), repeated))
            })
            .or_else(|| {
                let (path, call) = reverted(&edits)?;
                let (turn, step) = find(&turns, |step| step.calls().any(|known| known.id == call))?;
                let (words, target) = if steers {
                    (text.to_owned(), learn::target(text, Some(&turns[turn].steps[step])))
                } else {
                    (format!("Discarded its edit to {}", self.shown_path(&path)), None)
                };
                Some(self.correction(CorrectionKind::Reverted, &words, target, &turns, (turn, step), anchor.clone(), repeated))
            })
            .or_else(|| {
                if !steers {
                    return None;
                }
                let last = turns.iter().enumerate().rev().find_map(|(at, turn)| turn.steps.len().checked_sub(1).map(|step| (at, step)))?;
                let target = learn::target(text, Some(&turns[last.0].steps[last.1]));
                (target.is_some() || repeated)
                    .then(|| self.correction(CorrectionKind::Steered, text, target, &turns, last, anchor.clone(), repeated))
            });
        if let Some(correction) = correction {
            self.draft_guard(correction);
        }
    }

    fn shown_path(&self, path: &std::path::Path) -> String {
        path.strip_prefix(&self.cwd).unwrap_or(path).display().to_string().replace('\\', "/")
    }

    #[allow(clippy::too_many_arguments)]
    fn correction(
        &self,
        kind: CorrectionKind,
        text: &str,
        target: Option<String>,
        turns: &[Turn],
        (turn, step): (usize, usize),
        anchor: Option<ItemId>,
        repeated: bool,
    ) -> Correction {
        let found = &turns[turn];
        let example = Transcript {
            session: self.log.session().map(|id| id.to_string()).unwrap_or_default().into(),
            title: None,
            cwd: self.cwd.clone(),
            agent: None,
            roles: vec!["main".into()],
            turns: vec![Turn { user: found.user.clone(), steps: found.steps[..=step].to_vec() }],
        };
        Correction { kind, text: text.trim().to_owned(), target, example, anchor, repeated }
    }

    /// Draft a guard from `correction` with the light model, on a thread;
    /// what comes back is [`Inbox::Learned`].
    fn draft_guard(&mut self, correction: Correction) {
        let Log::Store { store, session, .. } = &self.log else { return };
        let (store, session) = (store.clone(), session.as_ref().map(|id| id.to_string()));
        let selector = self.shared.guards().settings.learn_model.clone().unwrap_or_else(|| "@smol".to_owned());
        let model = self.shared.resolve_model_for(&selector, self.model.as_ref()).map(|(model, _)| model).or_else(|| self.model.clone());
        let Some(model) = model else { return };
        let job = DraftJob {
            correction,
            agent_dir: self.shared.agent_dir.clone(),
            cwd: self.cwd.clone(),
            session,
            store,
            model: model_id(&model).to_string(),
        };
        let (providers, creds, tx) = (self.shared.providers.clone(), self.shared.creds.clone(), self.tx.clone());
        let spawned = thread::Builder::new().name("dove-agent-learn".into()).spawn(move || {
            let Ok(Some(auth)) = creds.resolve(&model.provider) else { return };
            let Some(provider) = providers.get(model.api) else { return };
            let mut ask = |context: dove_llm::Context| -> Option<AssistantMessage> {
                let options = StreamOptions { max_tokens: Some(learn::MAX_TOKENS), ..StreamOptions::default() };
                let mut reply = None;
                provider.stream(&model, &context, &options, &auth, &mut |event| {
                    if let StreamEvent::Done(message) = event {
                        reply = Some(message);
                    }
                    ControlFlow::Continue(())
                });
                let mut reply = reply.filter(|reply| !matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted))?;
                if reply.usage.cost.total == 0.0 {
                    price(&model, &mut reply.usage);
                }
                Some(reply)
            };
            let (suggestion, replies) = learn::draft(&job, &mut ask);
            if suggestion.is_some() || !replies.is_empty() {
                let _ = tx.send(Inbox::Learned { suggestion: suggestion.map(Box::new), replies });
            }
        });
        if let Err(error) = spawned {
            log::warn!("can't start the guard drafting thread: {error}");
        }
    }

    /// A draft came back: its cost is the session's; a suggestion shows
    /// (and is kept with the chat).
    pub(super) fn learned(&mut self, suggestion: Option<Box<GuardSuggestion>>, replies: Vec<AssistantMessage>) {
        for reply in &replies {
            self.usage_add(&reply.usage);
        }
        if !replies.is_empty() {
            self.emit_usage(None);
        }
        if let Some(suggestion) = suggestion {
            if let Ok(data) = serde_json::to_value(&*suggestion) {
                self.persist(EntryBody::Custom { custom_type: SUGGESTION_ENTRY.into(), data });
            }
            (self.emit)(Event::GuardSuggestion(*suggestion));
        }
    }

    /// A resumed chat's suggestions, as they stand now (dismissed ones
    /// gone).
    pub(super) fn restore_suggestions(&mut self, branch: &[crate::session::Entry]) {
        let kept: Vec<GuardSuggestion> = branch
            .iter()
            .filter_map(|entry| match &entry.body {
                EntryBody::Custom { custom_type, data } if custom_type == SUGGESTION_ENTRY => serde_json::from_value(data.clone()).ok(),
                _ => None,
            })
            .collect();
        if kept.is_empty() {
            return;
        }
        let statuses = learn::statuses(&self.shared.agent_dir, kept.iter().map(|suggestion| &*suggestion.id));
        for mut suggestion in kept {
            suggestion.status = statuses.get(&*suggestion.id).copied().unwrap_or(suggestion.status);
            if suggestion.status != SuggestionStatus::Dismissed {
                (self.emit)(Event::GuardSuggestion(suggestion));
            }
        }
    }
}

/// The turn and step `matches` finds, latest first.
fn find(turns: &[Turn], matches: impl Fn(&Step) -> bool) -> Option<(usize, usize)> {
    turns.iter().enumerate().rev().find_map(|(at, turn)| turn.steps.iter().rposition(&matches).map(|step| (at, step)))
}

/// The first file whose change by the agent is gone from the disk now: its
/// path, and the call of the last edit of it.
fn reverted(edits: &[(Diff, String)]) -> Option<(PathBuf, String)> {
    let mut paths: Vec<&PathBuf> = Vec::new();
    for (diff, _) in edits {
        if !paths.contains(&&diff.path) {
            paths.push(&diff.path);
        }
    }
    paths.into_iter().find_map(|path| {
        let of_path: Vec<&(Diff, String)> = edits.iter().filter(|(diff, _)| diff.path == *path).collect();
        let (first, last) = (of_path.first()?, of_path.last()?);
        let now = std::fs::read_to_string(path).ok();
        learn::reverted(first.0.old_text.as_deref(), &last.0.new_text, now.as_deref()).then(|| (path.clone(), last.1.clone()))
    })
}
