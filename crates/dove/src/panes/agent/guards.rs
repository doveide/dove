//! Guards in the chat: the words a firing reads as ("Guard · no-box-leak ·
//! rewound the edit") and where the guard controls were painted, for the
//! automation harness.

use std::{cell::RefCell, collections::BTreeMap};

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
            Some(GuardAnswer::Continue) => "paused · you let it go on".into(),
            Some(GuardAnswer::ChangeApproach(_)) => "paused · you changed its approach".into(),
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
