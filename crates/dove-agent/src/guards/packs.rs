//! The built-in packs, on by default: the behaviour guards with their
//! thresholds, and per-model packs for known failure modes.

use dove_agent_model::{Detector, GuardKind, GuardOrigin, GuardResponse, GuardSource};

use super::{
    builtin_id,
    spec::{Guard, InterruptMode, Repeat, default_threshold},
};

/// A built-in pack: its id, name, what it is for, and its guards.
pub struct PackDef {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}

pub const BEHAVIOUR: PackDef = PackDef {
    id: "builtin",
    name: "Behaviour",
    description: "Loops, the same failure again, edits that go back and forth, no progress, spend spikes, weakened tests, edits out of scope.",
};
pub const DEEPSEEK: PackDef =
    PackDef { id: "deepseek", name: "DeepSeek", description: "DeepSeek models repeating calls and dropping their plan." };
pub const TOOL_TEXT: PackDef = PackDef {
    id: "tool-text",
    name: "Tool calls",
    description: "Tool calls written as text instead of made, and calls to tools that don't exist.",
};

pub const LIVE_SHARE: PackDef = PackDef {
    id: "live-share",
    name: "Live Share",
    description: "In a Live Share session, an edit that would conflict with a teammate's change waits until the agent has \
                  agreed on it with the teammate's agent.",
};

pub const PACKS: [&PackDef; 4] = [&BEHAVIOUR, &DEEPSEEK, &TOOL_TEXT, &LIVE_SHARE];

/// One built-in guard.
struct Def {
    pack: &'static PackDef,
    name: &'static str,
    title: &'static str,
    description: &'static str,
    detector: Detector,
    threshold: Option<u32>,
    ladder: &'static [GuardResponse],
    /// How often it may fire again once it fired (its ladder aside).
    repeat: Repeat,
    models: &'static [&'static str],
    message: &'static str,
}

use GuardResponse::{Nudge, Pause, Rewind};

const DEFS: &[Def] = &[
    Def {
        pack: &BEHAVIOUR,
        name: "same-call",
        title: "Same call repeated",
        description: "The same tool call with the same arguments bringing the same result back, again and again: a loop \
                      that spends without learning anything. A result that changed (a test run after an edit, a page \
                      after a click) or an empty one (a wait) doesn't count.",
        detector: Detector::SameCall,
        threshold: None,
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "You have made this exact tool call {count} times with the same arguments ({detail}) and got the same result \
                  each time. Stop repeating it: use the result you already have, or try a different approach.",
    },
    Def {
        pack: &BEHAVIOUR,
        name: "same-failure",
        title: "Same failing command",
        description: "The same command failing with the same error: retrying it unchanged won't fix it.",
        detector: Detector::SameFailure,
        threshold: None,
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "`{detail}` has failed {count} times with the same error. Running it again unchanged will fail again. \
                  Read the error, change something (the code, the command, or your approach), or explain what blocks you.",
    },
    Def {
        pack: &BEHAVIOUR,
        name: "edit-oscillation",
        title: "Edits going back and forth",
        description: "A file edited back to a content it already had (A→B→A): the agent is undoing its own work.",
        detector: Detector::EditOscillation,
        threshold: None,
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "{detail} is back to a version it already had: your edits are going back and forth ({count} times). \
                  Stop and decide which version is right before you edit it again.",
    },
    Def {
        pack: &BEHAVIOUR,
        name: "reread",
        title: "Same range read again",
        description: "The same file range read again with no edit in between.",
        detector: Detector::Reread,
        threshold: None,
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "You have read {detail} {count} times and it hasn't changed since. Use what you read; don't read it again.",
    },
    Def {
        pack: &BEHAVIOUR,
        name: "no-progress",
        title: "No progress",
        description: "Many steps with no new file change and no new information.",
        detector: Detector::NoProgress,
        threshold: None,
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "The last {count} steps changed no file and found nothing new. Step back: say what you are trying to do, \
                  what you know, and pick the next step that moves the task forward, or report that you are stuck.",
    },
    Def {
        pack: &BEHAVIOUR,
        name: "spend-velocity",
        title: "Spend spiking",
        description: "Spend over the last five minutes above the pause level (a quarter of the task's budget, at least \
                      $0.50; with no budget, $2 a minute), or one step with 6× the average output, at least 32k tokens \
                      and $0.25 (a step that writes files doesn't count).",
        detector: Detector::SpendVelocity,
        threshold: None,
        ladder: &[Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "Spending is high: {detail}.",
    },
    Def {
        pack: &BEHAVIOUR,
        name: "test-weakening",
        title: "Tests weakened",
        description: "Tests deleted or skipped, or assertions removed, while making them pass; after a failed run, an \
                      assertion negated, dropped, or changed to expect what the failing run got.",
        detector: Detector::TestWeakening,
        threshold: None,
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "This edit weakens the tests ({detail}). Don't delete, skip or loosen tests, or change what they expect \
                  to what the code returns, to make them pass: fix the code under test. Change a test only when it \
                  contradicts the task, and say where.",
    },
    Def {
        pack: &BEHAVIOUR,
        name: "out-of-scope",
        title: "Edit out of scope",
        description: "An edit outside the agent's tree, or to a generated or vendored file.",
        detector: Detector::OutOfScope,
        threshold: None,
        ladder: &[Rewind, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "{detail}. Change files of the project you are working in, and not generated or vendored files, \
                  unless the task asks for it. Scratch scripts and test data go in `$TMPDIR`.",
    },
    Def {
        pack: &DEEPSEEK,
        name: "repeat-call",
        title: "DeepSeek: repeated call",
        description: "DeepSeek models tend to repeat a call; caught when the same call brings the same result back a second time.",
        detector: Detector::SameCall,
        threshold: Some(2),
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &["*deepseek*"],
        message: "You just made this exact call again ({detail}) and got the same result; it is already above. Do not call \
                  it again: continue from that result.",
    },
    Def {
        pack: &DEEPSEEK,
        name: "dropped-plan",
        title: "DeepSeek: plan dropped",
        description: "A plan (`plan`) left behind on a long run: an item is `doing`, many steps went by without a plan \
                      update, and files were edited that a later item names, or several that no item names. A nudge, at \
                      most once every 30 steps.",
        detector: Detector::DroppedPlan,
        threshold: None,
        ladder: &[Nudge],
        repeat: Repeat::Gap(super::behaviour::PLAN_DRIFT_STEPS),
        models: &["*deepseek*"],
        message: "Your plan hasn't changed in {count} steps and {detail}. If the work moved on, update the plan with \
                  `plan` (mark what is done, start the next item); if not, carry on.",
    },
    Def {
        pack: &TOOL_TEXT,
        name: "tool-call-as-text",
        title: "Tool call written as text",
        description: "A tool call written into the reply instead of made (DeepSeek markup the stream couldn't heal is \
                      removed from the reply). Calls that were healed into real calls don't count.",
        detector: Detector::ToolCallAsText,
        threshold: None,
        // Told twice in a row, then the user decides.
        ladder: &[Nudge, Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "You wrote a tool call as text ({detail}). Text is not executed. Make the call with the tool-calling \
                  interface instead.",
    },
    Def {
        pack: &TOOL_TEXT,
        name: "unknown-tool",
        title: "Unknown tool",
        description: "A call to a tool that doesn't exist.",
        detector: Detector::UnknownTool,
        threshold: None,
        ladder: &[Nudge, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "There is no tool `{detail}`. Use only these tools: {tools}.",
    },
    Def {
        pack: &LIVE_SHARE,
        name: "teammate-overlap",
        title: "Teammate's change",
        description: "An edit, write, or shell mutation that would conflict with a teammate's change to the same file \
                      in a Live Share session (the same or touching lines changed differently, a rename, a binary \
                      change, or the file deleted on one side): it is stopped until the agent has asked the \
                      teammate's agent about it and received an answer, and again once their version changes. Only \
                      fires in a shared repository.",
        detector: Detector::TeamOverlap,
        threshold: None,
        // The first attempt is rewound with the correction. Retrying the same
        // edit climbs to a pause, so the user decides when the teammate has
        // no agent, or their agent doesn't answer. `guards.teamAskFirst`
        // makes it a pause from the start (load.rs).
        ladder: &[Rewind, Pause],
        repeat: Repeat::Turn,
        models: &[],
        message: "{detail}",
    },
];

/// Every built-in guard, enabled as shipped.
pub fn builtin_guards() -> Vec<Guard> {
    DEFS.iter()
        .map(|def| Guard {
            id: builtin_id(def.pack.id, def.name),
            name: def.title.into(),
            description: def.description.into(),
            kind: GuardKind::Behaviour,
            source: GuardSource { origin: GuardOrigin::Builtin, pack: Some(def.pack.id.into()), path: None },
            enabled: true,
            default_enabled: true,
            message: def.message.into(),
            condition: Vec::new(),
            ast_condition: Vec::new(),
            scope: Vec::new(),
            globs: Vec::new(),
            interrupt_mode: InterruptMode::Always,
            models: def.models.iter().map(|model| (*model).to_owned()).collect(),
            roles: Vec::new(),
            nodes: Vec::new(),
            ladder: def.ladder.to_vec(),
            repeat: def.repeat,
            detector: Some(def.detector),
            threshold: def.threshold.unwrap_or_else(|| default_threshold(def.detector)),
            judge: None,
            judge_model: None,
        })
        .collect()
}
