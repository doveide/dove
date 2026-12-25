//! Guards in the chat: the words a firing reads as ("Guard · no-box-leak ·
//! rewound the edit") and where the guard controls were painted, for the
//! automation harness.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use dove_agents::{GuardAnswer, GuardFiring, GuardKind, GuardResponse, GuardTrigger, ToolCall, ToolKind};
use gpui_kit::*;

thread_local! {
    /// Where the guard controls were last painted (window px), by name, for
    /// the automation harness's `state` (`guards`).
    static TARGETS: RefCell<BTreeMap<String, Bounds<Pixels>>> = RefCell::default();
}

/// Records where its parent is painted as automation target `name`
/// (`chip:<firing>`, `wrong:<firing>`, `pause-continue`, ...).
pub(crate) fn probe(name: impl Into<String>) -> AnyElement {
    let name = name.into();
    canvas(
        move |bounds, _, _| {
            TARGETS.with(|targets| targets.borrow_mut().insert(name, bounds));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
    .into_any_element()
}

/// The guard controls' window-px centres, from their last paint.
#[cfg(automation)]
pub(crate) fn automation_targets() -> serde_json::Value {
    TARGETS.with(|targets| {
        targets
            .borrow()
            .iter()
            .map(|(name, bounds)| (name.clone(), serde_json::json!([f32::from(bounds.center().x), f32::from(bounds.center().y)])))
            .collect::<serde_json::Map<_, _>>()
            .into()
    })
}

/// "rewound the edit", "nudged", "paused · needs you".
pub(crate) fn outcome(firing: &GuardFiring, call: Option<&ToolCall>) -> String {
    match firing.response {
        GuardResponse::Nudge => "nudged".into(),
        // The call's kind, else the tool its pattern matched in (where the
        // call isn't at hand: Settings' latest firings).
        GuardResponse::Rewind => match call.map(|call| call.kind).or_else(|| match &firing.trigger {
            GuardTrigger::Pattern { tool: Some(tool), .. } => Some(dove_agents::tool_kind(tool, &serde_json::Value::Null)),
            _ => None,
        }) {
            Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => "rewound the edit".into(),
            Some(ToolKind::Execute) => "rewound the command".into(),
            Some(_) => "rewound the call".into(),
            None => "rewound the reply".into(),
        },
        GuardResponse::Pause => match &firing.answer {
            None => "paused · needs you".into(),
            Some(GuardAnswer::Continue) => match firing.auto_continued_secs {
                Some(0) => "paused · continued (no answer)".into(),
                Some(secs) => format!("paused · continued after {secs} s (no answer)"),
                None => "paused · you let it go on".into(),
            },
            Some(GuardAnswer::ChangeApproach(_)) => "paused · you changed its approach".into(),
            Some(GuardAnswer::Message) => "paused · your message answered it".into(),
            Some(GuardAnswer::Stop) => "paused · you stopped it".into(),
        },
    }
}

/// The chip's middle: what a behaviour guard saw ("same failing command
/// ×3"), else the guard's name.
pub(crate) fn subject(firing: &GuardFiring) -> String {
    match firing.kind {
        GuardKind::Behaviour if !firing.summary.is_empty() => firing.summary.clone(),
        _ => firing.name.clone(),
    }
}

/// Why a firing stepped in, the line every place says for it: what a
/// behaviour guard saw (its summary, "49915 output tokens ($1.80) in one
/// step, 9× the average", as the board's card and the notification say
/// after "Paused: "), not its description, which names every way it fires;
/// else why the guard is there (a file guard's own words), else what it
/// matched.
pub(crate) fn reason(firing: &GuardFiring) -> String {
    let (summary, why) = (firing.summary.trim(), firing.why.trim());
    match firing.kind {
        GuardKind::Behaviour if !summary.is_empty() => summary.to_owned(),
        _ if !why.is_empty() => why.to_owned(),
        _ => summary.to_owned(),
    }
}

/// Current wall-clock time as Unix milliseconds, matching [`dove_agents::Approval::expires_at`].
pub(crate) fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

/// Live countdown label for a guard pause that continues on its own at
/// `expires_at_ms` (`None` when the pause waits indefinitely).
pub(crate) fn countdown_label(expires_at_ms: Option<i64>, now_ms: i64) -> Option<String> {
    let expires = expires_at_ms?;
    let remaining_ms = expires.saturating_sub(now_ms).max(0) as u64;
    let secs = remaining_ms.div_ceil(1000);
    Some(if secs == 0 { "Continuing…".to_owned() } else { format!("Continuing in {secs} s") })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agents::{Detector, GuardOrigin, GuardSource};

    use super::*;

    fn firing(kind: GuardKind, trigger: GuardTrigger, summary: &str, why: &str) -> GuardFiring {
        GuardFiring {
            id: "f1".into(),
            guard: "builtin/spend-velocity".into(),
            name: "Spend spiking".into(),
            kind,
            source: GuardSource { origin: GuardOrigin::Builtin, pack: Some("behaviour".into()), path: None },
            trigger,
            summary: summary.into(),
            response: GuardResponse::Pause,
            message: String::new(),
            why: why.into(),
            tool: None,
            dropped: None,
            pause: Some("a1".into()),
            answer: None,
            auto_continued_secs: None,
            agent: None,
            tokens_saved: None,
            tokens_wasted: 0,
            at: 0,
            also: Vec::new(),
        }
    }

    /// #290: the board's card said the step's output, the chat's card the
    /// spend rate the guard's description names. Both say what it saw.
    #[test]
    fn a_behaviour_pause_gives_the_chat_the_boards_reason() {
        let summary = "49915 output tokens ($1.80) in one step, 9× the average";
        let trigger = GuardTrigger::Behaviour { detector: Detector::SpendVelocity, count: u32::MAX, detail: summary.into() };
        let spike = firing(GuardKind::Behaviour, trigger, summary, "Spend over the last five minutes above the pause level.");
        // The request's title as the agent words it (`pause_question`).
        let title = format!("Guard · {}: {}", spike.name, spike.summary);
        assert_eq!(crate::approvals::guard_pause(&title), Some(reason(&spike).as_str()));
        // A file guard's description is its author's reason.
        let trigger = GuardTrigger::Pattern { stream: dove_agents::GuardStream::Tool, excerpt: "git push".into(), tool: None, path: None };
        let push = firing(GuardKind::Pattern, trigger, "matched `git push`", "2 tests fail on this branch.");
        assert_eq!(reason(&push), "2 tests fail on this branch.");
    }

    #[test]
    fn countdown_label_counts_down_in_whole_seconds() {
        assert_eq!(countdown_label(None, 10_000), None);
        assert_eq!(countdown_label(Some(40_000), 10_000).as_deref(), Some("Continuing in 30 s"));
        assert_eq!(countdown_label(Some(40_000), 15_500).as_deref(), Some("Continuing in 25 s"));
        assert_eq!(countdown_label(Some(40_000), 40_000).as_deref(), Some("Continuing…"));
        assert_eq!(countdown_label(Some(40_000), 45_000).as_deref(), Some("Continuing…"));
    }

    #[test]
    fn auto_continued_outcome_is_distinguished_from_user_continue() {
        let trigger = GuardTrigger::Behaviour { detector: Detector::SameCall, count: 3, detail: "cargo test".into() };
        let mut f = firing(GuardKind::Behaviour, trigger, "same call ×3", "");
        f.answer = Some(GuardAnswer::Continue);
        assert_eq!(outcome(&f, None), "paused · you let it go on");
        f.auto_continued_secs = Some(30);
        assert_eq!(outcome(&f, None), "paused · continued after 30 s (no answer)");
        f.auto_continued_secs = Some(0);
        assert_eq!(outcome(&f, None), "paused · continued (no answer)");
    }
}
