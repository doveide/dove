//! Auto effort (`thinking: "auto"`): the session thinks at its model's
//! lowest useful effort (`low`, else the nearest level up) and goes to
//! `high` once, for good, when the task proves hard. A request at another
//! effort makes the provider write the conversation into its cache again
//! (on DeepSeek none of it is read), so the effort changes at most once.
//!
//! The signals are cheap and read from the loop: the same check failing
//! again after two edits meant to fix it, a loop guard firing again on a
//! later step (the agent went on looping after it was told), a plan of
//! [`BIG_PLAN`] items or more, a reply (or a helper's result) saying it is
//! stuck, the user asking for deep thinking or saying the task is hard. A
//! signal is applied at the next step boundary, so the next request goes
//! at `high`; the escalation is saved with the session ([`ENTRY`]).
//!
//! A helper of an Auto lead starts at the lead's level and runs its own
//! Auto ([`AutoEffort::for_helper`]); its assignment is the lead's text, so
//! only the user's own messages count as asking for deep thinking.

use std::{collections::HashMap, sync::LazyLock};

use dove_agent_model::{Detector, GuardFiring, GuardTrigger};
use dove_llm::{Effort, Json, Model, ToolResultMessage};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{clamp_effort, effort_name};
use crate::{
    session::{Entry, EntryBody},
    tools::bash,
};

/// The custom entry an Auto session saves: `{"state": "on", "level"}` when
/// it starts, `{"state": "escalated", "from", "to", "reason", "detail",
/// "step"}` when it goes to high, `{"state": "off"}` when a fixed level
/// replaces it. The last one on a branch is the session's state.
pub(crate) const ENTRY: &str = "dove_auto_effort";

/// A plan this long is a hard task.
pub(crate) const BIG_PLAN: usize = 8;

/// Failed fix rounds of one check (it failed, was edited, failed again)
/// that make a task hard.
const FIX_ROUNDS: u32 = 2;

/// The effort an escalated session thinks with.
const ESCALATED: Effort = Effort::High;

/// Why an Auto session went to high.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Reason {
    /// The same check failed again after two edits meant to fix it.
    CheckFailing,
    /// A loop guard fired on two steps.
    LoopGuard,
    /// The plan grew to [`BIG_PLAN`] items.
    BigPlan,
    /// A reply, or a helper's result, said it is stuck.
    Stuck,
    /// The user asked for deep thinking, or said the task is hard.
    UserAsked,
}

impl Reason {
    fn says(self) -> &'static str {
        match self {
            Reason::CheckFailing => "a check kept failing after fixes",
            Reason::LoopGuard => "a loop guard fired again",
            Reason::BigPlan => "the plan is long",
            Reason::Stuck => "the work got stuck",
            Reason::UserAsked => "you asked for deeper thinking",
        }
    }
}

/// Why it went to high, once it did.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Escalation {
    pub reason: Reason,
    pub detail: String,
}

impl Escalation {
    /// One line for the user: "a check kept failing after fixes (`cargo test`)".
    pub(crate) fn text(&self) -> String {
        if self.detail.is_empty() { self.reason.says().to_owned() } else { format!("{} ({})", self.reason.says(), self.detail) }
    }
}

/// One check command's fixes so far.
#[derive(Clone, Default)]
struct Fixing {
    /// A file was written or edited since it last failed.
    edited: bool,
    /// Times it failed again after such an edit.
    rounds: u32,
}

/// An Auto session's state.
#[derive(Clone, Default)]
pub(crate) struct AutoEffort {
    escalated: Option<Escalation>,
    /// The first signal since the last step boundary, applied there.
    pending: Option<Escalation>,
    /// The checks that are failing, by command.
    failing: HashMap<String, Fixing>,
    /// The step a loop guard first fired on.
    looped_at: Option<u64>,
}

impl AutoEffort {
    pub(crate) fn escalated(&self) -> Option<&Escalation> {
        self.escalated.as_ref()
    }

    /// A helper's own Auto: at the lead's level (high once the lead went
    /// there, and then for good), with its own signals.
    pub(crate) fn for_helper(&self) -> Self {
        Self { escalated: self.escalated.clone(), ..Self::default() }
    }

    /// The effort its requests go out with on `model`.
    pub(crate) fn level(&self, model: &Model) -> Option<Effort> {
        match self.escalated {
            Some(_) => clamp_effort(model, Some(ESCALATED)),
            None => lowest_useful(model),
        }
    }

    /// A signal: kept for the next step boundary, unless it went to high
    /// already or another signal is waiting.
    fn note(&mut self, reason: Reason, detail: String) {
        if self.escalated.is_none() && self.pending.is_none() {
            self.pending = Some(Escalation { reason, detail });
        }
    }

    /// At a step boundary: the escalation due now, once a session.
    pub(crate) fn take_due(&mut self) -> Option<Escalation> {
        if self.escalated.is_some() {
            return None;
        }
        let due = self.pending.take()?;
        self.escalated = Some(due.clone());
        Some(due)
    }

    /// A message from the user.
    pub(crate) fn user(&mut self, text: &str) {
        if let Some(found) = asks_to_think(text) {
            self.note(Reason::UserAsked, format!("“{found}”"));
        }
    }

    /// A reply of the model.
    pub(crate) fn reply(&mut self, text: &str) {
        if let Some(found) = says_stuck(text) {
            self.note(Reason::Stuck, format!("“{found}”"));
        }
    }

    /// The plan after a change.
    pub(crate) fn plan(&mut self, items: usize) {
        if items >= BIG_PLAN {
            self.note(Reason::BigPlan, format!("{items} items"));
        }
    }

    /// A guard fired on request `step`: one that saw the agent loop. A
    /// single repeat the model gets past once told (a mistyped tool name
    /// tried twice) is no hard task; a loop guard firing again on a later
    /// step is.
    pub(crate) fn guard(&mut self, firing: &GuardFiring, step: u64) {
        if firing.answer.is_some() {
            return;
        }
        let GuardTrigger::Behaviour { detector, .. } = &firing.trigger else { return };
        if !loop_detector(*detector) {
            return;
        }
        match self.looped_at {
            None => self.looped_at = Some(step),
            Some(first) if first < step => self.note(Reason::LoopGuard, firing.name.clone()),
            Some(_) => {}
        }
    }

    /// One step's calls as they ran (`(id, tool, args)`) and their results,
    /// in call order: checks that keep failing after fixes, helpers that
    /// report they are stuck.
    pub(crate) fn ran(&mut self, calls: &[(String, String, Json)], results: &[ToolResultMessage]) {
        for ((_, name, args), result) in calls.iter().zip(results) {
            match name.as_str() {
                "bash" => {
                    let command = args.get("command").and_then(Json::as_str).unwrap_or_default();
                    match bash::check_outcome(command, &text(result), result.is_error) {
                        Some(true) => {
                            self.failing.remove(command.trim());
                        }
                        Some(false) => {
                            let fixing = self.failing.entry(command.trim().to_owned()).or_default();
                            if fixing.edited {
                                fixing.rounds += 1;
                            }
                            fixing.edited = false;
                            if fixing.rounds >= FIX_ROUNDS {
                                let detail = format!("`{}` after {} fixes", clip(command.trim(), 80), fixing.rounds);
                                self.note(Reason::CheckFailing, detail);
                            }
                        }
                        None => {}
                    }
                }
                "write" | "edit" if !result.is_error => self.failing.values_mut().for_each(|fixing| fixing.edited = true),
                "task" => {
                    if let Some(found) = says_stuck(&text(result)) {
                        self.note(Reason::Stuck, format!("a helper: “{found}”"));
                    }
                }
                _ => {}
            }
        }
    }
}

/// A detector that sees the agent going round: the same call or failure
/// again and again, steps that change nothing.
fn loop_detector(detector: Detector) -> bool {
    matches!(detector, Detector::SameCall | Detector::SameFailure | Detector::NoProgress)
}

/// The lowest effort worth asking `model` for: `low`, else the nearest
/// level up (a model that only lists lower ones: its highest). `None` when
/// it has no reasoning control.
pub(crate) fn lowest_useful(model: &Model) -> Option<Effort> {
    let spec = model.thinking.as_ref()?;
    if spec.efforts.is_empty() {
        return Some(Effort::Low);
    }
    spec.efforts.iter().copied().filter(|effort| *effort >= Effort::Low).min().or_else(|| spec.efforts.iter().copied().max())
}

/// The entry an Auto session saves when it starts at `level`.
pub(crate) fn on_entry(level: Option<Effort>) -> EntryBody {
    EntryBody::Custom { custom_type: ENTRY.into(), data: json!({ "state": "on", "level": level.map(effort_name) }) }
}

/// The entry saved when a fixed level replaces Auto.
pub(crate) fn off_entry() -> EntryBody {
    EntryBody::Custom { custom_type: ENTRY.into(), data: json!({ "state": "off" }) }
}

/// The entry saved when it goes to high, before request `step`.
pub(crate) fn escalated_entry(escalation: &Escalation, from: Option<Effort>, to: Option<Effort>, step: u64) -> EntryBody {
    EntryBody::Custom {
        custom_type: ENTRY.into(),
        data: json!({
            "state": "escalated",
            "from": from.map(effort_name),
            "to": to.map(effort_name),
            "reason": escalation.reason,
            "detail": escalation.detail,
            "step": step,
        }),
    }
}

/// A resumed branch's Auto state: `None` when it isn't (or no longer) set
/// to Auto.
pub(crate) fn restore(branch: &[Entry]) -> Option<AutoEffort> {
    let data = branch.iter().rev().find_map(|entry| match &entry.body {
        EntryBody::Custom { custom_type, data } if custom_type == ENTRY => Some(data),
        _ => None,
    })?;
    match data.get("state").and_then(Json::as_str)? {
        "on" => Some(AutoEffort::default()),
        "escalated" => {
            let reason = serde_json::from_value(data.get("reason")?.clone()).ok()?;
            let detail = data.get("detail").and_then(Json::as_str).unwrap_or_default().to_owned();
            Some(AutoEffort { escalated: Some(Escalation { reason, detail }), ..AutoEffort::default() })
        }
        _ => None,
    }
}

/// The user asks for deep thinking, or says the task is hard: what said so.
static THINK_HARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(?:
            ultrathink
          | think\ (?:really\ |very\ |extra\ )?(?:hard(?:er)?|deep(?:ly)?|carefully|thoroughly)
          | think\ (?:it|this)\ through
          | deep(?:ly)?\ think(?:ing)?
          | (?:hard|difficult|tricky|tough|subtle|nasty)\ (?:bug|problem|issue|task|one)
          | (?:this|it)(?:'s|’s|\ is)\ (?:a\ )?(?:really\ |very\ |quite\ |pretty\ |rather\ )?(?:hard|difficult|tricky|tough)(?P<to>\ to)?
        )\b",
    )
    .expect("valid regex")
});

/// A reply says it is stuck: what said so.
static STUCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(?:
            (?:i'm|i’m|i\ am|i've\ been|i’ve\ been)\ (?:still\ |really\ )?(?:stuck|going\ (?:around\ )?in\ circles|out\ of\ ideas)
          | i\ (?:can't|can’t|cannot)\ (?:seem\ to\ )?(?:figure\ out|work\ out|find\ (?:out\ )?why)
          | i\ (?:can't|can’t|cannot)\ seem\ to\ (?:fix|get)
          | not\ sure\ (?:how\ to\ proceed|what(?:'s|’s|\ is)\ (?:wrong|going\ on))
        )\b",
    )
    .expect("valid regex")
});

fn asks_to_think(text: &str) -> Option<String> {
    THINK_HARD
        .captures_iter(text)
        // "it's hard to read" says nothing of the task.
        .find(|found| found.name("to").is_none())
        .map(|found| found[0].to_owned())
}

fn says_stuck(text: &str) -> Option<String> {
    STUCK.find(text).map(|found| found.as_str().to_owned())
}

fn text(result: &ToolResultMessage) -> String {
    super::text_of(&result.content)
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_llm::{Api, Compat, Content, Pricing, ThinkingMode, ThinkingSpec};

    use super::*;

    fn result(name: &str, text: &str, is_error: bool) -> ToolResultMessage {
        ToolResultMessage {
            tool_call_id: format!("{name}-id"),
            tool_name: name.into(),
            content: vec![Content::Text { text: text.into(), text_signature: None }],
            is_error,
            timestamp: 0,
        }
    }

    fn call(name: &str, args: Json) -> (String, String, Json) {
        (format!("{name}-id"), name.into(), args)
    }

    fn model(efforts: Option<Vec<Effort>>) -> Model {
        Model {
            provider: "fake".into(),
            id: "m".into(),
            name: "M".into(),
            api: Api::AnthropicMessages,
            base_url: "".into(),
            context_window: 100_000,
            max_tokens: 4096,
            images: false,
            thinking: efforts.map(|efforts| ThinkingSpec { mode: ThinkingMode::Effort, efforts, budgets: None }),
            pricing: Pricing { input: 1.0, output: 1.0, cache_read: 0.1, cache_write: 1.0 },
            compat: Compat::default(),
            headers: Vec::new(),
        }
    }

    /// Run `pytest` failing, after an edit when `edit`.
    fn failing_run(auto: &mut AutoEffort, edit: bool) {
        let mut calls = Vec::new();
        let mut results = Vec::new();
        if edit {
            calls.push(call("edit", serde_json::json!({ "path": "a.py" })));
            results.push(result("edit", "ok", false));
        }
        calls.push(call("bash", serde_json::json!({ "command": "python -m pytest -q" })));
        results.push(result("bash", "1 failed, 2 passed", true));
        auto.ran(&calls, &results);
    }

    #[test]
    fn starts_at_the_lowest_useful_level_and_escalates_to_high() {
        use Effort::*;
        let auto = AutoEffort::default();
        assert_eq!(auto.level(&model(Some(vec![Low, Medium, High, Max]))), Some(Low));
        // No `low`: the nearest level up, not `minimal`.
        assert_eq!(auto.level(&model(Some(vec![Minimal, Medium, High]))), Some(Medium));
        assert_eq!(auto.level(&model(Some(vec![Minimal]))), Some(Minimal));
        assert_eq!(auto.level(&model(Some(Vec::new()))), Some(Low));
        assert_eq!(auto.level(&model(None)), None);
        let mut auto = AutoEffort::default();
        auto.user("this is a hard bug, take your time");
        assert_eq!(auto.take_due().map(|due| due.reason), Some(Reason::UserAsked));
        assert_eq!(auto.level(&model(Some(vec![Low, Medium, High, Max]))), Some(High));
        assert_eq!(auto.level(&model(Some(vec![Low, XHigh]))), Some(Low), "no level at or below high: its lowest");
    }

    #[test]
    fn a_check_failing_after_two_fixes_escalates() {
        let mut auto = AutoEffort::default();
        failing_run(&mut auto, false);
        failing_run(&mut auto, true);
        assert!(auto.take_due().is_none(), "one failed fix round");
        // Failing again without an edit is no fix round.
        failing_run(&mut auto, false);
        assert!(auto.take_due().is_none());
        failing_run(&mut auto, true);
        let due = auto.take_due().expect("two failed fix rounds");
        assert_eq!(due.reason, Reason::CheckFailing);
        assert!(due.detail.contains("pytest"), "{}", due.detail);
        // A pass in between starts over.
        let mut auto = AutoEffort::default();
        failing_run(&mut auto, false);
        failing_run(&mut auto, true);
        auto.ran(&[call("bash", serde_json::json!({ "command": "python -m pytest -q" }))], &[result("bash", "3 passed", false)]);
        failing_run(&mut auto, true);
        failing_run(&mut auto, true);
        assert!(auto.take_due().is_none());
    }

    #[test]
    fn each_signal_escalates_and_only_once() {
        let signals: [(Reason, fn(&mut AutoEffort)); 6] = [
            (Reason::UserAsked, |auto| auto.user("Please think hard about this one.")),
            (Reason::Stuck, |auto| auto.reply("I'm stuck: the test still fails the same way.")),
            (Reason::Stuck, |auto| {
                auto.ran(&[call("task", Json::Null)], &[result("task", "Worker: I cannot figure out why the parser drops it.", false)])
            }),
            (Reason::BigPlan, |auto| auto.plan(BIG_PLAN)),
            (Reason::CheckFailing, |auto| {
                failing_run(auto, false);
                failing_run(auto, true);
                failing_run(auto, true);
            }),
            (Reason::LoopGuard, |auto| {
                auto.guard(&firing(Detector::SameCall), 4);
                auto.guard(&firing(Detector::SameFailure), 7);
            }),
        ];
        for (reason, signal) in signals {
            let mut auto = AutoEffort::default();
            signal(&mut auto);
            assert_eq!(auto.take_due().map(|due| due.reason), Some(reason));
            assert_eq!(auto.escalated().map(|done| done.reason), Some(reason));
            // Never a second switch.
            for again in signals {
                (again.1)(&mut auto);
                assert!(auto.take_due().is_none());
            }
        }
        assert!(loop_detector(Detector::SameFailure) && loop_detector(Detector::NoProgress));
        assert!(!loop_detector(Detector::Reread) && !loop_detector(Detector::ToolCallAsText));
        assert!(!loop_detector(Detector::EditOscillation) && !loop_detector(Detector::TestWeakening));
    }

    fn firing(detector: Detector) -> GuardFiring {
        use dove_agent_model::{GuardKind, GuardOrigin, GuardResponse, GuardSource};
        GuardFiring {
            id: "f".into(),
            guard: "deepseek/repeat-call".into(),
            name: "DeepSeek: repeated call".into(),
            kind: GuardKind::Behaviour,
            source: GuardSource { origin: GuardOrigin::Builtin, pack: None, path: None },
            trigger: GuardTrigger::Behaviour { detector, count: 2, detail: "tool".into() },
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
        }
    }

    /// The Discord run: a mistyped tool name tried twice brought a repeat
    /// guard and a same-failure guard on one step, and the model went on.
    #[test]
    fn one_step_of_loop_guards_is_no_signal_and_a_second_is() {
        let mut auto = AutoEffort::default();
        auto.guard(&firing(Detector::SameCall), 19);
        auto.guard(&firing(Detector::SameFailure), 19);
        // Not a loop of the kind that makes a task hard.
        auto.guard(&firing(Detector::Reread), 20);
        auto.guard(&firing(Detector::EditOscillation), 21);
        assert!(auto.take_due().is_none());
        auto.guard(&firing(Detector::NoProgress), 30);
        assert_eq!(auto.take_due().map(|due| due.reason), Some(Reason::LoopGuard));
    }

    #[test]
    fn a_helper_starts_at_its_leads_level_with_its_own_signals() {
        use Effort::*;
        let model = model(Some(vec![Low, Medium, High, Max]));
        let mut lead = AutoEffort::default();
        lead.plan(BIG_PLAN - 1);
        let helper = lead.for_helper();
        assert_eq!(helper.level(&model), Some(Low));
        lead.plan(BIG_PLAN);
        assert!(lead.take_due().is_some());
        let mut helper = lead.for_helper();
        assert_eq!(helper.level(&model), Some(High), "after the lead went high");
        helper.plan(BIG_PLAN);
        assert!(helper.take_due().is_none(), "already high: no second switch");
        let mut fresh = AutoEffort::default().for_helper();
        failing_run(&mut fresh, false);
        failing_run(&mut fresh, true);
        failing_run(&mut fresh, true);
        assert_eq!(fresh.take_due().map(|due| due.reason), Some(Reason::CheckFailing), "its own signals");
    }

    #[test]
    fn everyday_words_are_no_signal() {
        let mut auto = AutoEffort::default();
        auto.user("Add a --verbose flag; it's hard to read the output without it. Think about the README too.");
        auto.reply("The tests pass now. I was stuck-free; nothing hard-coded remains.");
        auto.plan(BIG_PLAN - 1);
        assert!(auto.take_due().is_none());
        for text in ["ultrathink", "This is tricky.", "it’s a really difficult problem", "think it through", "deep thinking please"] {
            assert!(asks_to_think(text).is_some(), "{text}");
        }
    }

    #[test]
    fn a_resumed_branch_keeps_its_state() {
        let entry = |body: EntryBody| Entry { id: "e".into(), parent_id: None, seq: 0, created_at: 0, body };
        assert!(restore(&[]).is_none());
        let on = restore(&[entry(on_entry(Some(Effort::Low)))]).unwrap();
        assert!(on.escalated().is_none());
        let due = Escalation { reason: Reason::BigPlan, detail: "9 items".into() };
        let escalated = [entry(on_entry(Some(Effort::Low))), entry(escalated_entry(&due, Some(Effort::Low), Some(Effort::High), 4))];
        assert_eq!(restore(&escalated).unwrap().escalated(), Some(&due));
        assert!(restore(&[entry(on_entry(Some(Effort::Low))), entry(off_entry())]).is_none());
    }
}
