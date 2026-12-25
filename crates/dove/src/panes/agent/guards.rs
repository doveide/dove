//! Guards in the chat: the words a firing reads as ("Guard · no-box-leak ·
//! rewound the edit") and where the guard controls were painted, for the
//! automation harness.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use dove_agents::{Detector, GuardAnswer, GuardFiring, GuardKind, GuardResponse, GuardStream, GuardTrigger, ToolCall, ToolKind};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Tokens;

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

/// Maximum lines kept in a single expandable detail block on a guard card.
const DETAIL_MAX_LINES: usize = 12;
/// Maximum characters kept in a single expandable detail block on a guard card.
const DETAIL_MAX_CHARS: usize = 1200;
/// Maximum characters kept for one string field inside pretty-printed tool JSON.
const ARG_STRING_MAX_CHARS: usize = 240;

/// Structured details shown when expanding a guard pause card or a guard step
/// in the work log so the user can see what triggered the guard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GuardDetails {
    /// Short heading for the trigger ("Repeated call", "Matched in tool call",
    /// "Judge verdict", …).
    pub what_label: &'static str,
    /// The concrete value that tripped the guard: command / tool call + args,
    /// matched excerpt, judge verdict, file path, spend breakdown, etc.
    pub what: Option<String>,
    /// Whether `what` should render in monospace.
    pub what_mono: bool,
    /// Tool name or title when it adds context beyond `what`.
    pub tool: Option<String>,
    /// File path when it adds context beyond `what`.
    pub path: Option<String>,
    /// Pretty-printed tool input when it adds detail beyond `what`.
    pub input: Option<String>,
    /// Why the guard exists (`firing.why`, i.e. its description).
    pub rule: Option<String>,
    /// Correction sent to the agent (for nudges, rewinds, or answered pauses).
    pub message: Option<String>,
    /// Other guards that fired on the same step (`firing.also`).
    pub also: Vec<String>,
}

impl GuardDetails {
    pub(crate) fn is_empty(&self) -> bool {
        self.what.is_none()
            && self.tool.is_none()
            && self.path.is_none()
            && self.input.is_none()
            && self.rule.is_none()
            && self.message.is_none()
            && self.also.is_empty()
    }
}

/// Build the expandable details for `firing` (enriched with the linked `call`
/// when available in the session transcript).
pub(crate) fn details(firing: &GuardFiring, call: Option<&ToolCall>) -> GuardDetails {
    let call_path = call.and_then(call_path_of);
    let call_cmd = call.and_then(|c| c.input.as_ref()).and_then(command_from_input);
    let call_input = call.and_then(|c| c.input.as_ref()).and_then(format_tool_input);
    let call_title = call.map(|c| c.title.trim().to_owned()).filter(|s| !s.is_empty());

    let (what_label, what_mono, mut what, mut tool, mut path, mut input) = match &firing.trigger {
        GuardTrigger::Behaviour { detector, detail, .. } => {
            let (label, mono) = match detector {
                Detector::SameCall => ("Repeated call", true),
                Detector::SameFailure => ("Failing command", true),
                Detector::EditOscillation => ("Oscillating file", true),
                Detector::Reread => ("Repeated read", true),
                Detector::NoProgress => ("Stalled", false),
                Detector::SpendVelocity => ("Spend", false),
                Detector::TestWeakening => ("Weakened tests", false),
                Detector::OutOfScope => ("Out of scope", false),
                Detector::ToolCallAsText => ("Written as text", true),
                Detector::UnknownTool => ("Unknown tool", true),
                Detector::DroppedPlan => ("Plan drift", false),
                Detector::TeamOverlap => ("Teammate overlap", false),
            };
            let detail = detail.trim();
            // For commands, prefer the full command from the tool call's input
            // over `behaviour::describe`'s 120-char single-line truncation.
            let what = if matches!(detector, Detector::SameCall | Detector::SameFailure)
                && let Some(cmd) = call_cmd.as_ref()
            {
                Some(clip_block(cmd))
            } else if !detail.is_empty() {
                Some(clip_block(detail))
            } else {
                call_title.clone()
            };
            let input = if call_cmd.is_some() && matches!(detector, Detector::SameCall | Detector::SameFailure) {
                None
            } else {
                call_input.filter(|args| what.as_deref() != Some(args.as_str()))
            };
            (label, mono, what, call_title, call_path, input)
        }
        GuardTrigger::Pattern { stream, excerpt, tool: pat_tool, path: pat_path } => {
            let label = match stream {
                GuardStream::Tool => "Matched in tool call",
                GuardStream::Text => "Matched in reply",
                GuardStream::Thinking => "Matched in thinking",
            };
            let what = (!excerpt.trim().is_empty()).then(|| clip_block(excerpt));
            let tool = pat_tool.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).or(call_title);
            let path = pat_path.as_ref().map(|p| p.display().to_string()).or(call_path);
            let input = call_input.filter(|args| what.as_deref() != Some(args.as_str()));
            (label, true, what, tool, path, input)
        }
        GuardTrigger::Judge { verdict, .. } => {
            let what = (!verdict.trim().is_empty()).then(|| clip_block(verdict));
            let input = call_input.filter(|args| what.as_deref() != Some(args.as_str()));
            ("Judge verdict", false, what, call_title, call_path, input)
        }
    };

    // Drop redundant metadata when `what` already shows the exact same string.
    if let Some(w) = what.as_deref() {
        let w_stem = w.trim_end_matches('…');
        if tool.as_deref().is_some_and(|t| {
            let bare = t.strip_prefix("$ ").unwrap_or(t).trim_end_matches('…');
            !bare.is_empty() && (bare == w || w.starts_with(bare) || bare.starts_with(w_stem))
        }) {
            tool = None;
        }
        if path.as_deref() == Some(w) {
            path = None;
        }
        if input.as_deref() == Some(w) {
            input = None;
        }
    }
    // If `what` is still empty but `input` has content, promote `input` to `what`.
    if what.is_none()
        && let Some(args) = input.take()
    {
        what = Some(args);
    }

    let rule = (!firing.why.trim().is_empty()).then(|| firing.why.trim().to_owned());
    let message = clean_guard_message(&firing.message);
    let also = firing
        .also
        .iter()
        .map(|other| if other.summary.trim().is_empty() { other.name.clone() } else { format!("{}: {}", other.name, other.summary) })
        .collect();

    GuardDetails { what_label, what, what_mono, tool, path, input, rule, message, also }
}

/// Fallback details when a guard pause approval has no matching [`GuardFiring`]
/// in memory: surface `approval.detail` when it adds information beyond the
/// summary line already shown on the card.
pub(crate) fn fallback_details(approval_detail: Option<&str>, shown_why: Option<&str>) -> Option<GuardDetails> {
    let text = approval_detail.map(str::trim).filter(|s| !s.is_empty())?;
    if shown_why.map(str::trim) == Some(text) {
        return None;
    }
    Some(GuardDetails { what_label: "Details", what: Some(clip_block(text)), ..GuardDetails::default() })
}

/// Render the expandable details panel shared by guard pause cards and
/// expanded guard steps in the work log.
pub(crate) fn render_details_box(details: &GuardDetails, t: &Tokens) -> AnyElement {
    let meta = match (details.tool.as_deref(), details.path.as_deref()) {
        (Some(tool), Some(path)) => Some(format!("{tool} · {path}")),
        (Some(tool), None) => Some(tool.to_owned()),
        (None, Some(path)) => Some(path.to_owned()),
        (None, None) => None,
    };
    let mut box_el =
        v_flex().w_full().gap(px(6.)).px(px(9.)).py(px(7.)).rounded(px(6.)).bg(t.shade(0x4d)).border_1().border_color(t.border_subtle);

    if details.what.is_some() || meta.is_some() {
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .items_center()
            .child(
                div()
                    .flex_none()
                    .text_size(px(10.5))
                    .line_height(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_muted)
                    .child(details.what_label),
            )
            .children(meta.map(|meta| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(14.))
                    .text_color(t.text_faint)
                    .child(SharedString::from(meta))
            }));
        box_el = box_el.child(v_flex().w_full().gap(px(3.)).child(header).children(details.what.as_ref().map(|what| {
            div()
                .w_full()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(t.text)
                .when(details.what_mono, |el| el.font_family(t.mono_font.clone()))
                .child(SharedString::from(what.clone()))
        })));
    }

    if let Some(input) = &details.input {
        box_el = box_el.child(
            v_flex()
                .w_full()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text_muted)
                        .child("Arguments"),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(input.clone())),
                ),
        );
    }

    if let Some(rule) = &details.rule {
        box_el = box_el.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(t.text_muted)
                .child(SharedString::from(rule.clone())),
        );
    }

    if let Some(message) = &details.message {
        box_el = box_el.child(
            v_flex()
                .w_full()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text_muted)
                        .child("Sent to agent"),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(message.clone())),
                ),
        );
    }

    if !details.also.is_empty() {
        box_el = box_el.child(
            v_flex()
                .w_full()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text_muted)
                        .child("Also triggered"),
                )
                .children(details.also.iter().map(|entry| {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(11.5))
                        .line_height(px(15.))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(entry.clone()))
                })),
        );
    }

    box_el.into_any_element()
}

fn call_path_of(call: &ToolCall) -> Option<String> {
    call.diff.as_ref().map(|diff| diff.path.display().to_string()).or_else(|| call.locations.first().map(|path| path.display().to_string()))
}

fn command_from_input(input: &serde_json::Value) -> Option<String> {
    input.get("command").and_then(serde_json::Value::as_str).map(str::trim).filter(|cmd| !cmd.is_empty()).map(str::to_owned)
}

fn format_tool_input(input: &serde_json::Value) -> Option<String> {
    if input.is_null() {
        return None;
    }
    if let Some(obj) = input.as_object()
        && obj.is_empty()
    {
        return None;
    }
    if let Some(cmd) = command_from_input(input)
        && input.as_object().is_some_and(|obj| obj.len() == 1)
    {
        return Some(clip_block(&cmd));
    }
    let compact = compact_json(input);
    serde_json::to_string_pretty(&compact).ok().map(|s| clip_block(&s))
}

fn compact_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => {
            let count = text.chars().count();
            if count > ARG_STRING_MAX_CHARS {
                let prefix: String = text.chars().take(ARG_STRING_MAX_CHARS).collect();
                serde_json::Value::String(format!("{prefix}… (+{} chars)", count - ARG_STRING_MAX_CHARS))
            } else {
                serde_json::Value::String(text.clone())
            }
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(items.iter().map(compact_json).collect()),
        serde_json::Value::Object(map) => serde_json::Value::Object(map.iter().map(|(k, v)| (k.clone(), compact_json(v))).collect()),
        other => other.clone(),
    }
}

fn clip_block(text: &str) -> String {
    let trimmed = text.trim();
    let mut lines: Vec<&str> = Vec::new();
    let mut chars = 0usize;
    let mut cut = false;
    for (ix, line) in trimmed.lines().enumerate() {
        if ix >= DETAIL_MAX_LINES {
            cut = true;
            break;
        }
        let line_len = line.chars().count();
        if chars + line_len > DETAIL_MAX_CHARS {
            let room = DETAIL_MAX_CHARS.saturating_sub(chars);
            if room > 0 {
                let end = line.char_indices().nth(room).map_or(line.len(), |(at, _)| at);
                lines.push(&line[..end]);
            }
            cut = true;
            break;
        }
        lines.push(line);
        chars += line_len + 1;
    }
    let mut out = lines.join("\n");
    if cut {
        out.push('…');
    }
    out
}

fn clean_guard_message(message: &str) -> Option<String> {
    let mut text = message.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with("<dove-guard")
        && let Some((_, rest)) = text.split_once('>')
    {
        text = rest.trim();
        if let Some(stripped) = text.strip_suffix("</dove-guard>") {
            text = stripped.trim();
        }
    }
    (!text.is_empty()).then(|| clip_block(text))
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

    #[test]
    fn details_surface_repeated_command_and_rule_for_behaviour_guard() {
        let trigger =
            GuardTrigger::Behaviour { detector: Detector::SameCall, count: 3, detail: "python dump_client.py --verbose…".into() };
        let mut f = firing(
            GuardKind::Behaviour,
            trigger,
            "same call ×3",
            "DeepSeek models tend to repeat a call; caught when the same call brings the same result back a second time.",
        );
        f.also.push(dove_agents::AlsoFired {
            id: "f2".into(),
            guard: "builtin/same-call".into(),
            name: "Same call repeated".into(),
            summary: "same call ×3".into(),
            response: GuardResponse::Nudge,
        });
        let call = ToolCall {
            id: "c1".into(),
            kind: ToolKind::Execute,
            title: "$ python dump_client.py --verbose".into(),
            status: dove_agents::ToolStatus::Done,
            output: "ok".into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: Some(serde_json::json!({ "command": "python dump_client.py --verbose --full" })),
            exit: None,
        };
        let d = details(&f, Some(&call));
        assert_eq!(d.what_label, "Repeated call");
        assert!(d.what_mono);
        assert_eq!(d.what.as_deref(), Some("python dump_client.py --verbose --full"));
        assert_eq!(d.tool, None, "redundant truncated `$ ...` command title is omitted");
        assert!(d.rule.as_deref().unwrap().contains("DeepSeek models tend to repeat"));
        assert_eq!(d.also, vec!["Same call repeated: same call ×3"]);
    }

    #[test]
    fn details_surface_pattern_excerpt_path_and_clean_message() {
        let trigger = GuardTrigger::Pattern {
            stream: GuardStream::Tool,
            excerpt: "let n = parse(s).unwrap();".into(),
            tool: Some("edit".into()),
            path: Some(std::path::PathBuf::from("src/lib.rs")),
        };
        let mut f = firing(GuardKind::Pattern, trigger, "matched in `edit` on src/lib.rs", "Library code returns errors.");
        f.message = "<dove-guard guard=\"no-unwrap\" action=\"paused\">\nUse `?` instead.\n</dove-guard>".into();
        let d = details(&f, None);
        assert_eq!(d.what_label, "Matched in tool call");
        assert!(d.what_mono);
        assert_eq!(d.what.as_deref(), Some("let n = parse(s).unwrap();"));
        assert_eq!(d.tool.as_deref(), Some("edit"));
        assert_eq!(d.path.as_deref(), Some("src/lib.rs"));
        assert_eq!(d.rule.as_deref(), Some("Library code returns errors."));
        assert_eq!(d.message.as_deref(), Some("Use `?` instead."));
    }

    #[test]
    fn details_truncate_large_tool_arguments_and_fallback_when_no_firing() {
        let trigger = GuardTrigger::Judge { verdict: "Drops production table.".into(), cost_usd: 0.001 };
        let f = firing(GuardKind::Judge, trigger, "judge: Drops production table.", "Never drop prod tables.");
        let big = "x".repeat(400);
        let call = ToolCall {
            id: "c2".into(),
            kind: ToolKind::Edit,
            title: "write: dump.sql".into(),
            status: dove_agents::ToolStatus::Pending,
            output: String::new(),
            locations: vec![std::path::PathBuf::from("dump.sql")],
            diff: None,
            duration: None,
            card: None,
            input: Some(serde_json::json!({ "path": "dump.sql", "content": big })),
            exit: None,
        };
        let d = details(&f, Some(&call));
        assert_eq!(d.what_label, "Judge verdict");
        assert!(!d.what_mono);
        assert_eq!(d.what.as_deref(), Some("Drops production table."));
        assert!(d.input.as_deref().unwrap().contains("(+160 chars)"));
        assert_eq!(d.path.as_deref(), Some("dump.sql"));

        assert!(fallback_details(Some("same call ×3"), Some("same call ×3")).is_none());
        let fb = fallback_details(Some("The agent tripped “DeepSeek: repeated call” (cargo test)."), Some("same call ×3")).unwrap();
        assert_eq!(fb.what.as_deref(), Some("The agent tripped “DeepSeek: repeated call” (cargo test)."));
    }
}
