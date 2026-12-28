//! Keeping a flow run for its Runs tab (`dove_flow::runs`): every run of a
//! user's flow (not the built-in one) writes what happened to its file as
//! it goes: node states, what went through each wire, who said what to
//! whom, spend, your answers, pauses and the end.
//!
//! A run holds its [`Recorder`]; the bus, which only knows a run by id,
//! reaches it through [`said`].

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, PoisonError, Weak},
    time::Instant,
};

use dove_agent_model::{FlowEvent, MessageKind, NodeState, RunOutcome};
use dove_flow::runs::{self, Ev, Mark, Outcome, RunHead, RunStore, RunWriter, Said, StartedBy};

use super::{Payload, run::FlowRun};

/// Runs being written, by run id.
static LIVE: LazyLock<Mutex<HashMap<String, Weak<Recorder>>>> = LazyLock::new(Mutex::default);

pub(crate) struct Recorder {
    writer: RunWriter,
    started: Instant,
}

impl Recorder {
    /// Start `run`'s file; `None` for the built-in flow, No flow, or when it can't be written.
    pub fn begin(run: &FlowRun, try_run: bool) -> Option<Arc<Self>> {
        let flow = &run.compiled.flow;
        if !run.compiled.is_custom() {
            return None;
        }
        let trigger = run.node(&run.trigger).map(|node| node.kind.clone());
        let by = started_by(trigger.as_ref(), run.payload().data.as_ref(), try_run);
        let head = RunHead {
            id: run.id.to_string(),
            flow: flow.id.clone(),
            flow_name: flow.name.clone(),
            number: 0,
            asked: asked(&run.payload().text),
            by,
            try_run,
            session: run.session(),
            started_at: run.started_at(),
            flow_file: dove_flow::to_json(flow),
            again_from: run.payload().data.as_ref().and_then(|data| data.get("againFrom")).and_then(|again| {
                let from = again.get("run")?.as_str()?.to_owned();
                let node = again.get("node")?.as_str()?.to_owned();
                let number = RunStore::open(&run.cx.shared.agent_dir).find(&from).map_or(0, |record| record.head.number);
                Some(runs::AgainFrom { run: from, number, node })
            }),
        };
        let writer = match RunStore::open(&run.cx.shared.agent_dir).begin(head) {
            Ok(writer) => writer,
            Err(error) => {
                log::warn!("can't keep flow run {}: {error}", run.id);
                return None;
            }
        };
        let recorder = Arc::new(Self { writer, started: Instant::now() });
        let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
        live.retain(|_, recorder| recorder.strong_count() > 0);
        live.insert(run.id.to_string(), Arc::downgrade(&recorder));
        Some(recorder)
    }

    pub fn number(&self) -> u32 {
        self.writer.head.number
    }

    pub fn write(&self, ev: Ev) {
        self.writer.write(self.started.elapsed().as_millis() as u64, ev);
    }

    /// A [`FlowEvent`] as the record keeps it (wires come from [`Self::wire`],
    /// which has what they carried).
    pub fn flow_event(&self, event: &FlowEvent) {
        let ev = match event {
            FlowEvent::Node { node, state, detail, .. } => {
                let (mark, why) = mark(state);
                Ev::Node { node: node.to_string(), mark, detail: detail.clone().or(why) }
            }
            FlowEvent::Copy { node, agent, .. } => Ev::Copy { node: node.to_string(), agent: agent.to_string() },
            FlowEvent::Spend { node, node_usd, .. } => Ev::Spend { node: node.as_ref().map(ToString::to_string), usd: *node_usd },
            FlowEvent::RunFinished { outcome, cost_usd, .. } => Ev::End {
                outcome: match outcome {
                    RunOutcome::Success => Outcome::Success,
                    RunOutcome::Failure(why) => Outcome::Failure { why: why.to_string() },
                    RunOutcome::Stopped => Outcome::Stopped,
                },
                cost: *cost_usd,
            },
            _ => return,
        };
        self.write(ev);
    }

    /// Something went through `wire`: a result keeps its text (clipped).
    pub fn wire(&self, wire: &str, label: &str, payload: &Payload, result: bool) {
        let text = if result { runs::clip(&payload.text, runs::TEXT_MAX).to_owned() } else { String::new() };
        let label = if result && label == "result" && !text.is_empty() { runs::lines(&text) } else { label.to_owned() };
        self.write(Ev::Wire { wire: wire.to_owned(), label, text, files: payload.files.clone() });
    }
}

/// What a run was asked: its request's first line.
fn asked(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    runs::excerpt(line, 200)
}

fn mark(state: &NodeState) -> (Mark, Option<String>) {
    match state {
        NodeState::Idle | NodeState::Queued => (Mark::Queued, None),
        NodeState::Running => (Mark::Running, None),
        NodeState::Waiting => (Mark::Waiting, None),
        NodeState::NeedsYou => (Mark::NeedsYou, None),
        NodeState::Done => (Mark::Done, None),
        NodeState::Failed(why) => (Mark::Failed, Some(why.to_string())),
        NodeState::Skipped => (Mark::Skipped, None),
    }
}

/// What started a run from `trigger`, with what the trigger sent (`data`:
/// `pr`, `issue`).
fn started_by(trigger: Option<&dove_flow::NodeKind>, data: Option<&serde_json::Value>, try_run: bool) -> StartedBy {
    let number = |key: &str| data.and_then(|data| data.get(key)).and_then(serde_json::Value::as_u64);
    match trigger {
        _ if try_run => StartedBy::TryIt,
        Some(dove_flow::NodeKind::OnPrComment { .. }) => StartedBy::PrComment { pr: number("pr") },
        Some(dove_flow::NodeKind::OnPullRequest { .. }) => StartedBy::PullRequest { pr: number("pr") },
        Some(dove_flow::NodeKind::OnMerge { .. }) => StartedBy::Merge { pr: number("pr") },
        Some(dove_flow::NodeKind::OnIssue { .. }) => StartedBy::Issue { issue: number("issue") },
        Some(dove_flow::NodeKind::OnSchedule { .. }) => StartedBy::Schedule,
        Some(dove_flow::NodeKind::OnFileSave { .. }) => StartedBy::FileSave,
        _ => StartedBy::Task,
    }
}

/// Agents of run `run` talked (the bus).
pub(crate) fn said(run: &str, from: &str, to: &str, kind: MessageKind, body: &str) {
    let said = match kind {
        MessageKind::Message => Said::Message,
        MessageKind::Question => Said::Question,
        MessageKind::Answer => Said::Answer,
        MessageKind::Handoff => Said::Handoff,
        MessageKind::Result => Said::Result,
    };
    note(run, Ev::Said { from: from.to_owned(), to: to.to_owned(), said, body: runs::clip(body, runs::TEXT_MAX).to_owned() });
}

/// Write `ev` to run `run`'s record, if it keeps one.
pub(crate) fn note(run: &str, ev: Ev) {
    let recorder = LIVE.lock().unwrap_or_else(PoisonError::into_inner).get(run).and_then(Weak::upgrade);
    if let Some(recorder) = recorder {
        recorder.write(ev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_node_keeps_why_and_the_request_its_first_line() {
        assert_eq!(mark(&NodeState::Failed("2 of 14 failed".into())), (Mark::Failed, Some("2 of 14 failed".to_owned())));
        assert_eq!(asked("\n  reverse crc_update in libz-mod.so\n\nmore"), "reverse crc_update in libz-mod.so");
    }

    #[test]
    fn a_run_names_the_trigger_that_started_it() {
        use dove_flow::NodeKind;
        let pr = serde_json::json!({ "pr": 12, "url": "https://github.com/o/r/pull/12", "branch": "main" });
        let issue = serde_json::json!({ "issue": 7, "url": "https://github.com/o/r/issues/7", "labels": [] });
        assert_eq!(started_by(Some(&NodeKind::OnPullRequest { branch: None }), Some(&pr), false), StartedBy::PullRequest { pr: Some(12) });
        assert_eq!(started_by(Some(&NodeKind::OnMerge { branch: None }), Some(&pr), false), StartedBy::Merge { pr: Some(12) });
        assert_eq!(started_by(Some(&NodeKind::OnIssue { label: None }), Some(&issue), false), StartedBy::Issue { issue: Some(7) });
        assert_eq!(started_by(Some(&NodeKind::OnIssue { label: None }), Some(&issue), true), StartedBy::TryIt);
        assert_eq!(started_by(Some(&NodeKind::OnPrompt), None, false), StartedBy::Task);
        assert_eq!(StartedBy::Issue { issue: Some(7) }.started_from(), "Started from issue #7");
    }
}
