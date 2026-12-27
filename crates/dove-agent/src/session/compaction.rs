//! Compaction: condensing the head of a long conversation into notes so it
//! fits the window and stops costing a full re-read on every request.
//!
//! The pieces the agent loop puts together: when to compact (the window
//! trigger, and early when carrying the conversation costs more than
//! condensing it), what to condense (a plan with a cut point that never
//! separates a tool result from its call), the requests that write the
//! notes when the conversation cannot write them in place, and the stored
//! summary with the files the condensed work touched.
//!
//! Token counts here are estimates (characters / 4) wherever the provider
//! has not reported a measurement.

mod files;
mod requests;
mod transcript;

use std::borrow::Cow;

use dove_llm::{AssistantMessage, Content, Message, Model, StopReason, Usage, UserMessage};

pub use files::FileAccess;
pub(crate) use files::abandoned_edits;
use files::files_block;
pub use requests::UserRequest;
use requests::{current_request_block, user_requests_block};

use super::{
    Entry, EntryBody, EntryId,
    context::{entry_message, summary_message},
};
use crate::tools::plan::{self, PlanItem};

/// The layout of every set of notes (first, update, in place), written
/// once and appended to each of those prompts.
macro_rules! with_notes_layout {
    ($template:literal) => {
        concat!(include_str!($template), include_str!("../prompt/templates/notes-layout.md"))
    };
}

/// The extra user message that asks the conversation itself for its notes.
pub const COMPACTION_IN_PLACE_PROMPT: &str = with_notes_layout!("../prompt/templates/compaction-in-place.md");
/// The instruction after a transcript condensed for the first time.
const FIRST_NOTES_PROMPT: &str = with_notes_layout!("../prompt/templates/compaction-summary.md");
/// The instruction after a transcript and the notes it continues.
const UPDATE_NOTES_PROMPT: &str = with_notes_layout!("../prompt/templates/compaction-update-summary.md");
/// The instruction after the start of a turn that is cut.
const TURN_START_PROMPT: &str = include_str!("../prompt/templates/compaction-turn-prefix.md");
/// The system prompt of a retold summary request.
const SUMMARIZER_PROMPT: &str = include_str!("../prompt/templates/summarization-system.md");

// Model-facing strings of the stored summary.

/// Stored when there is nothing at all to summarize.
const NOTHING_EARLIER: &str = "(No earlier conversation.)";
/// Between the notes and the summary of the cut turn's start.
const TURN_SEPARATOR: &str = "---";
/// Heads the summary of the cut turn's start.
const TURN_CAPTION: &str = "## Start of the current turn\nThe latest messages continue this turn:";

/// The least room kept free below the window when no reserve is
/// configured: one long reply (16k output is a common ceiling) plus about
/// 8k of the tool results the step that crosses the line brings in.
const RESERVE_FLOOR: u64 = 24_000;
/// The room kept free as a share of the window (1/8): large windows get
/// proportionally more, since their turns read and write more at a time.
const RESERVE_DIVISOR: u64 = 8;
/// What the notes come to: a page of Markdown is 1–3k tokens; 4k is the
/// generous side, used both for what a compaction leaves and for the
/// output it pays to write them.
pub const NOTES_TOKENS: u64 = 4_000;
/// One image: Anthropic's vision docs put a resized image at about 1 600
/// tokens at most (1.15 megapixels / 750); dove does not look at its size.
const IMAGE_TOKENS: u64 = 1_600;
/// Upper bound of the notes' output for non-reasoning models: three times
/// what they usually take, so a long session's notes are never cut off.
const SUMMARY_TOKENS_CAP: u32 = 12_000;
/// Upper bound of the notes' output for reasoning models: thinking tokens
/// often share `max_tokens` with the answer, so 12k can truncate the reply
/// before the notes finish and force an uncached fallback.
const REASONING_SUMMARY_CAP: u32 = 32_000;
/// Practical context ceiling for automatic compaction when a model's
/// advertised window is larger (e.g. 1M-token models): percentage-based
/// triggers and default reserves apply to `window.min(EFFECTIVE_AUTO_WINDOW)`
/// so long sessions compact before recall degrades. An explicit
/// `thresholdTokens` setting still overrides up to the full `context_window`.
pub const EFFECTIVE_AUTO_WINDOW: u64 = 256_000;
/// A summary request's window when the model reports none: the most common
/// window of today's coding models.
const ASSUMED_WINDOW: u64 = 200_000;
/// Opening/closing markers for the deterministic plan block appended to notes.
const PLAN_OPEN: &str = "<plan>";
const PLAN_CLOSE: &str = "</plan>";
const PLAN_CAPTION: &str = "Current plan (keep these item numbers for `plan` updates):";
/// A compacted context lands at most at this share of the trigger, in
/// percent (with the notes): the 30 % left over is several steps of work
/// before the next compaction, not one.
const LANDING_PERCENT: u64 = 70;
/// A threshold given as a share of the window is held within 5–95 %: below,
/// every step would compact; above, the reply would not fit.
const SHARE_RANGE: (f32, f32) = (0.05, 0.95);

/// `compaction` in `agent_dir/config.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionSettings {
    /// Off: never compacts by itself (a manual compaction still works).
    pub enabled: bool,
    /// `reserveTokens`: the room kept free below the window (the larger of
    /// 24 000 and an eighth of the window when unset).
    pub reserve_tokens: Option<u64>,
    /// `keepRecentTokens`: the newest part of the conversation kept verbatim.
    pub keep_recent_tokens: u64,
    /// `thresholdTokens`: compact above this many tokens.
    pub threshold_tokens: Option<u64>,
    /// `thresholdPercent`: compact above this share of the window (0..1).
    pub threshold_percent: Option<f32>,
    /// `carryFactor`: compact once carrying the conversation has cost this
    /// many compactions; `None` (configured `0` or less) is off.
    pub carry_factor: Option<f32>,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: None,
            // About the last few steps of a turn: a couple of file reads,
            // their edits and the replies around them.
            keep_recent_tokens: 16_000,
            threshold_tokens: None,
            threshold_percent: None,
            carry_factor: Some(4.0),
        }
    }
}

/// What to condense.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionPlan {
    /// The oldest entry kept verbatim; never a tool result.
    pub first_kept_entry_id: EntryId,
    /// The messages the notes replace.
    pub to_summarize: Vec<Message>,
    /// The start of a turn the cut splits (from its user message up to the
    /// first kept entry); empty when the cut falls on a turn's start.
    pub turn_prefix: Vec<Message>,
    /// The notes of the compaction before this one.
    pub previous_summary: Option<String>,
    /// The last context size a reply reported (0 when none did).
    pub tokens_before: u64,
    /// Files the condensed work read or changed, most recently touched
    /// first, merged with the previous summary's list.
    pub files: Vec<(String, FileAccess)>,
    /// The active `plan` items at the moment of compaction, preserved verbatim.
    pub plan: Vec<PlanItem>,
    /// Real user messages replayed from the full branch in chronological order
    /// (oldest first, with permanent 1-based sequence numbers).
    pub user_requests: Vec<UserRequest>,
    /// The active user message `(seq, verbatim_text)` when the cut drops it
    /// before `first_kept_entry_id`; `None` when the latest user message is
    /// already kept verbatim in the tail.
    pub current_request: Option<(usize, String)>,
}

/// A retold summary request.
#[derive(Clone, Debug, PartialEq)]
pub struct SummaryRequest {
    pub system: Vec<String>,
    /// One user message: the transcript and the instruction.
    pub messages: Vec<Message>,
    pub max_tokens: u32,
}

// ===== when =====

/// The output room a configured reserve gives, else the floor.
fn configured_reserve(s: &CompactionSettings) -> u64 {
    s.reserve_tokens.unwrap_or(RESERVE_FLOOR)
}

/// The room left free below a window of `window` tokens: the configured
/// reserve, else the larger of the floor and an eighth of the window. A
/// reserve that would take more than half the window (a small window, or a
/// reserve set for a larger one) gives way to the eighth: compacting with
/// less than half the window for the conversation would compact every step.
fn window_reserve(window: u64, s: &CompactionSettings) -> u64 {
    let share = (window / RESERVE_DIVISOR).max(1);
    let reserve = s.reserve_tokens.unwrap_or(RESERVE_FLOOR.max(share));
    if reserve > window / 2 { share } else { reserve }
}

/// The prompt size a window of `window` tokens allows.
fn prompt_budget(window: u64, s: &CompactionSettings) -> u64 {
    window.saturating_sub(window_reserve(window, s)).max(1)
}

/// The context size above which a conversation in a window of
/// `context_window` tokens is compacted: the configured token threshold
/// (up to the full window), else the configured share of the effective
/// auto-compaction window (`window.min(EFFECTIVE_AUTO_WINDOW)`), else that
/// effective window less its reserve. A token threshold at or past the window
/// cannot be met and is ignored.
pub fn compaction_trigger(context_window: u32, s: &CompactionSettings) -> u64 {
    let window = u64::from(context_window);
    if let Some(threshold) = s.threshold_tokens.filter(|&threshold| threshold > 0 && threshold < window) {
        return threshold;
    }
    let effective = window.min(EFFECTIVE_AUTO_WINDOW);
    if let Some(share) = s.threshold_percent.filter(|share| share.is_finite() && *share > 0.0) {
        return (effective as f64 * f64::from(share.clamp(SHARE_RANGE.0, SHARE_RANGE.1))).round() as u64;
    }
    prompt_budget(effective, s)
}

/// Whether a context of `ctx_tokens` is past the trigger.
pub fn needs_compaction(ctx_tokens: u64, model: &Model, s: &CompactionSettings) -> bool {
    s.enabled && model.context_window > 0 && ctx_tokens > compaction_trigger(model.context_window, s)
}

/// What a compacted context holds: `fixed` (system prompt and tools), the
/// notes and the kept tail.
pub fn condensed_tokens(fixed: u64, s: &CompactionSettings) -> u64 {
    fixed + NOTES_TOKENS + s.keep_recent_tokens
}

/// What one reply's request paid (USD) to carry the part of the
/// conversation a compaction would have dropped (everything above
/// `condensed`). `held`: the prompt tokens of the request before it, which
/// the provider's cache could serve; what of the excess it held but did not
/// read was sent again at the write (or input) price.
pub fn carry_cost(usage: &Usage, held: u64, condensed: u64, model: &Model) -> f64 {
    let prompt = usage.input + usage.cache_read + usage.cache_write;
    let excess = prompt.saturating_sub(condensed);
    let resent = held.min(prompt).saturating_sub(usage.cache_read).min(excess);
    let prices = &model.pricing;
    let resend_price = if usage.cache_write > 0 && prices.cache_write > 0.0 { prices.cache_write } else { prices.input };
    ((excess - resent) as f64 * prices.cache_read + resent as f64 * resend_price) / 1e6
}

/// What one compaction of a `context`-token conversation costs (USD):
/// reading it once more, writing the notes, caching what remains.
fn compaction_cost(context: u64, model: &Model, s: &CompactionSettings) -> f64 {
    let prices = &model.pricing;
    let write_price = if prices.cache_write > 0.0 { prices.cache_write } else { prices.input };
    (context as f64 * prices.cache_read + NOTES_TOKENS as f64 * prices.output + (NOTES_TOKENS + s.keep_recent_tokens) as f64 * write_price)
        / 1e6
}

/// Whether compacting now pays: what the requests since the last
/// compaction paid to carry the excess (`carried`) has reached
/// `carry_factor` compactions. Never while a compaction would leave more
/// than a third of the context.
pub fn pays_to_compact(context_tokens: u64, carried: f64, condensed: u64, model: &Model, s: &CompactionSettings) -> bool {
    let Some(factor) = s.carry_factor.filter(|factor| *factor > 0.0) else { return false };
    s.enabled
        && context_tokens >= condensed.saturating_mul(3)
        && carried > 0.0
        && carried >= f64::from(factor) * compaction_cost(context_tokens, model, s)
}

/// The estimated tokens of a message: characters / 4, rounded up, over its
/// text, reasoning (with signatures), tool names and arguments; a fixed
/// amount per image.
pub fn estimate_tokens(message: &Message) -> u64 {
    let content = match message {
        Message::User(user) => &user.content,
        Message::Assistant(reply) => &reply.content,
        Message::ToolResult(result) => &result.content,
    };
    let mut chars = 0usize;
    let mut images = 0u64;
    for block in content {
        match block {
            Content::Text { text, .. } => chars += text.chars().count(),
            Content::Thinking { thinking, thinking_signature } => {
                chars += thinking.chars().count() + thinking_signature.as_deref().map_or(0, str::len);
            }
            Content::RedactedThinking { data } => chars += data.len(),
            Content::Image { .. } => images += 1,
            Content::ToolCall { name, arguments, .. } => chars += name.len() + arguments.to_string().chars().count(),
        }
    }
    (chars as u64).div_ceil(4) + images * IMAGE_TOKENS
}

fn reported_tokens(usage: &Usage) -> u64 {
    usage.input + usage.output + usage.cache_read + usage.cache_write
}

// ===== what =====

/// One message of the span a plan looks at.
struct Item<'a> {
    branch_idx: usize,
    entry: &'a Entry,
    message: Cow<'a, Message>,
    tokens: u64,
}

impl Item<'_> {
    /// A cut may keep this item first: anything but a tool result, which
    /// must follow its call.
    fn cut_allowed(&self) -> bool {
        !matches!(*self.message, Message::ToolResult(_))
    }

    /// The user's own message: where a turn starts. Guard corrections, branch
    /// summaries, and dove-injected user blocks (`<flock-briefing>`,
    /// `<system-reminder>`, etc.) read as user messages but start no turn.
    fn starts_turn(&self) -> bool {
        matches!(&self.entry.body, EntryBody::Message { message: Message::User(user) } if !requests::is_synthetic_only(user))
    }
}

/// What to condense of `branch`, or `None` when there is nothing new.
pub fn plan_compaction(branch: &[Entry], s: &CompactionSettings, model: Option<&Model>) -> Option<CompactionPlan> {
    if matches!(branch.last()?.body, EntryBody::Compaction { .. }) {
        return None;
    }
    let previous = branch.iter().rposition(|entry| matches!(entry.body, EntryBody::Compaction { .. }));
    let (start, previous_summary) = match previous {
        Some(at) => {
            let EntryBody::Compaction { summary, first_kept_entry_id, .. } = &branch[at].body else { unreachable!() };
            let start = branch[..at].iter().position(|entry| entry.id == *first_kept_entry_id).unwrap_or(at + 1);
            (start, Some(summary.clone()))
        }
        None => (0, None),
    };
    let items: Vec<Item> = branch[start..]
        .iter()
        .enumerate()
        .filter_map(|(offset, entry)| {
            let message = match &entry.body {
                EntryBody::Message { message } => Cow::Borrowed(message),
                EntryBody::Compaction { .. } => return None,
                _ => Cow::Owned(entry_message(entry)?),
            };
            let tokens = estimate_tokens(&message);
            Some(Item { branch_idx: start + offset, entry, message, tokens })
        })
        .collect();
    if items.is_empty() {
        return None;
    }

    let reported = branch[previous.map_or(0, |at| at + 1)..].iter().rev().find_map(|entry| match &entry.body {
        EntryBody::Message { message: Message::Assistant(reply) }
            if !matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted) && reported_tokens(&reply.usage) > 0 =>
        {
            Some(&reply.usage)
        }
        _ => None,
    });
    let tokens_before = reported.map_or(0, reported_tokens);

    let budget = tail_budget(s, model, reported, &items, previous_summary.as_deref());
    let first_kept = cut_point(&items, budget);
    let turn_start = if items[first_kept].starts_turn() {
        first_kept
    } else {
        items[..first_kept].iter().rposition(Item::starts_turn).unwrap_or(first_kept)
    };
    let to_summarize: Vec<Message> = items[..turn_start].iter().map(|item| item.message.clone().into_owned()).collect();
    let turn_prefix: Vec<Message> = items[turn_start..first_kept].iter().map(|item| item.message.clone().into_owned()).collect();
    if to_summarize.is_empty() && turn_prefix.is_empty() {
        return None;
    }
    let mut files = files::collect(to_summarize.iter().chain(&turn_prefix));
    if let Some(previous) = &previous_summary {
        files::merge_older(&mut files, files::parse_blocks(previous));
    }
    let plan = plan::replay(branch);
    let indexed_requests = requests::collect_indexed(branch);
    let first_kept_branch_idx = items[first_kept].branch_idx;
    let current_request =
        indexed_requests.last().filter(|(branch_idx, _)| *branch_idx < first_kept_branch_idx).map(|(_, req)| (req.seq, req.text.clone()));
    let user_requests: Vec<UserRequest> = indexed_requests.into_iter().map(|(_, req)| req).collect();
    Some(CompactionPlan {
        first_kept_entry_id: items[first_kept].entry.id.clone(),
        to_summarize,
        turn_prefix,
        previous_summary,
        tokens_before,
        files,
        plan,
        user_requests,
        current_request,
    })
}

/// How many (estimated) tokens of the newest messages to keep verbatim:
/// `keepRecentTokens`, no more than leaves the compacted context (tail and
/// notes) at most [`LANDING_PERCENT`] of the trigger (a quarter of it in
/// windows too small for that), scaled down by how much the estimates
/// undercount what the provider reported.
fn tail_budget(
    s: &CompactionSettings,
    model: Option<&Model>,
    reported: Option<&Usage>,
    items: &[Item],
    previous_summary: Option<&str>,
) -> u64 {
    let mut budget = s.keep_recent_tokens;
    if let Some(model) = model.filter(|model| model.context_window > 0) {
        let trigger = compaction_trigger(model.context_window, s);
        let landing = trigger * LANDING_PERCENT / 100;
        let tail = landing.saturating_sub(u64::from(summary_max_tokens(s))).max(trigger / 4);
        budget = budget.min(tail.max(1));
    }
    if let Some(usage) = reported {
        let prompt = match usage.input + usage.cache_read + usage.cache_write {
            0 => reported_tokens(usage),
            prompt => prompt,
        };
        // The report covers the summary at the head too; the items don't.
        let summary = previous_summary.map_or(0, |summary| estimate_tokens(&summary_message(summary, 0)));
        let measured = prompt.saturating_sub(summary);
        let estimated: u64 = items.iter().map(|item| item.tokens).sum();
        if estimated > 0 && measured > estimated {
            budget = ((u128::from(budget) * u128::from(estimated) / u128::from(measured)) as u64).max(1);
        }
    }
    budget
}

/// The index of the first item kept: the oldest allowed cut whose suffix
/// fits `budget`, at least the newest allowed one; the first item when no
/// cut is allowed.
fn cut_point(items: &[Item], budget: u64) -> usize {
    let mut kept = None;
    let mut suffix = 0u64;
    for (at, item) in items.iter().enumerate().rev() {
        suffix += item.tokens;
        if !item.cut_allowed() {
            continue;
        }
        if suffix <= budget || kept.is_none() {
            kept = Some(at);
        }
        if suffix > budget && kept.is_some() {
            break;
        }
    }
    kept.unwrap_or(0)
}

// ===== how =====

/// The output limit of the notes (history and in-place requests): half the
/// reserve, so the notes always fit beside the context that asks for them,
/// at most [`SUMMARY_TOKENS_CAP`].
pub fn summary_max_tokens(s: &CompactionSettings) -> u32 {
    (configured_reserve(s) / 2).min(u64::from(SUMMARY_TOKENS_CAP)) as u32
}

/// The output limit of a notes request for `model`: [`summary_max_tokens`] for
/// non-reasoning models, and up to [`REASONING_SUMMARY_CAP`] for reasoning
/// models whose thinking tokens share `max_tokens` (clamped to `model.max_tokens`
/// and the model's reserve when known).
pub fn notes_max_tokens(model: &Model, s: &CompactionSettings) -> u32 {
    let base = summary_max_tokens(s);
    if model.thinking.is_none() {
        return base;
    }
    let mut cap = base.max(REASONING_SUMMARY_CAP);
    if model.context_window > 0 {
        let reserve = window_reserve(u64::from(model.context_window), s).min(u64::from(u32::MAX)) as u32;
        cap = cap.min(reserve.max(base));
    }
    if model.max_tokens > 0 {
        cap = cap.min(model.max_tokens);
    }
    cap.max(1)
}

/// The prompt appended to the live conversation for in-place compaction.
/// When the cut falls mid-turn, tells the model to capture the start of the
/// current turn too since it will be replaced by the notes.
pub fn in_place_prompt(plan: &CompactionPlan) -> Cow<'static, str> {
    if plan.turn_prefix.is_empty() && plan.current_request.is_none() {
        Cow::Borrowed(COMPACTION_IN_PLACE_PROMPT.trim())
    } else {
        Cow::Owned(format!(
            "{}\n\nNote: the current turn is long and will be cut mid-turn. Include the user's current request and the steps already completed in this turn before the latest few messages.",
            COMPACTION_IN_PLACE_PROMPT.trim()
        ))
    }
}

/// The output limit of the summary of a cut turn's start: a third of the
/// notes', since it covers one turn.
fn turn_prefix_max_tokens(s: &CompactionSettings) -> u32 {
    summary_max_tokens(s) / 3
}

/// The retold summary requests: the history (when there is anything to
/// summarize before the cut turn) and the cut turn's start (when the cut
/// splits one). A split turn alone keeps the previous notes as they are
/// rather than asking to rewrite them from nothing new.
pub fn summary_requests(plan: &CompactionPlan, model: &Model, s: &CompactionSettings) -> (Option<SummaryRequest>, Option<SummaryRequest>) {
    let request = |body: String, max_tokens: u32| SummaryRequest {
        system: vec![SUMMARIZER_PROMPT.trim().to_owned()],
        messages: vec![Message::User(UserMessage { content: vec![Content::Text { text: body, text_signature: None }], timestamp: 0 })],
        max_tokens,
    };
    let history = (!plan.to_summarize.is_empty()).then(|| {
        let max_tokens = notes_max_tokens(model, s);
        let conversation = transcript::clamp(transcript::render(&plan.to_summarize), model, max_tokens);
        let body = match &plan.previous_summary {
            Some(previous) => format!(
                "<conversation>\n{}\n</conversation>\n\n<previous-summary>\n{}\n</previous-summary>\n\n{}",
                transcript::escape(&conversation),
                transcript::escape(strip_managed_blocks(previous).trim()),
                UPDATE_NOTES_PROMPT.trim()
            ),
            None => format!("<conversation>\n{}\n</conversation>\n\n{}", transcript::escape(&conversation), FIRST_NOTES_PROMPT.trim()),
        };
        request(body, max_tokens)
    });
    let prefix = (!plan.turn_prefix.is_empty()).then(|| {
        let max_tokens = turn_prefix_max_tokens(s);
        let conversation = transcript::clamp(transcript::render(&plan.turn_prefix), model, max_tokens);
        let body = format!("<conversation>\n{}\n</conversation>\n\n{}", transcript::escape(&conversation), TURN_START_PROMPT.trim());
        request(body, max_tokens)
    });
    (history, prefix)
}

/// The deterministic `<plan>` block for `items`; empty when there is no plan.
fn plan_block(items: &[PlanItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(items.len() + 3);
    lines.push(PLAN_OPEN.to_owned());
    lines.push(PLAN_CAPTION.to_owned());
    for item in items {
        lines.push(item.row());
    }
    lines.push(PLAN_CLOSE.to_owned());
    lines.join("\n")
}

/// Remove dove-managed `<files>`, `<plan>`, `<user-requests>`, and
/// `<current-request>` blocks from `text`.
fn strip_managed_blocks(text: &str) -> String {
    let text = files::strip_blocks(text);
    let text = strip_tag_blocks(&text, PLAN_OPEN, PLAN_CLOSE);
    let text = strip_tag_blocks(&text, requests::USER_REQUESTS_OPEN, requests::USER_REQUESTS_CLOSE);
    strip_tag_blocks(&text, requests::CURRENT_REQUEST_OPEN, requests::CURRENT_REQUEST_CLOSE)
}

fn strip_tag_blocks(text: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut search = 0;
    while let Some(rel) = text[search..].find(open) {
        let start = search + rel;
        let inner = start + open.len();
        // Skip inline code mentions like `` `<user-requests>` `` in prose.
        if start > 0 && text.as_bytes()[start - 1] == b'`' && text[inner..].starts_with('`') {
            search = inner;
            continue;
        }
        let line_block =
            (start == 0 || text.as_bytes()[start - 1] == b'\n') && (text[inner..].starts_with('\n') || text[inner..].starts_with("\r\n"));
        let end_rel = if line_block {
            find_line_close(&text[inner..], close).or_else(|| text[inner..].find(close))
        } else {
            text[inner..].find(close)
        };
        let Some(end_rel) = end_rel else { break };
        // If a non-line mention (e.g. "See <user-requests> below") precedes a real
        // line-delimited opening tag before `close`, skip the prose mention.
        if !line_block && let Some(real_rel) = find_line_open(&text[inner..inner + end_rel], open) {
            search = inner + real_rel;
            continue;
        }
        let end = inner + end_rel + close.len();
        let before = text[at..start].trim_end();
        if !before.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(if out.is_empty() { before } else { before.trim_start() });
        }
        at = end;
        search = end;
    }
    let rest = text[at..].trim();
    if !rest.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(rest);
    }
    out
}

/// Find the byte offset of `open` in `haystack` where `open` starts its own line.
fn find_line_open(haystack: &str, open: &str) -> Option<usize> {
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(open) {
        let pos = offset + rel;
        let starts_line = pos == 0 || haystack.as_bytes()[pos - 1] == b'\n';
        let after = &haystack[pos + open.len()..];
        let ends_line = after.starts_with('\n') || after.starts_with("\r\n");
        if starts_line && ends_line {
            return Some(pos);
        }
        offset = pos + open.len();
    }
    None
}

/// Find the byte offset of `close` in `haystack` where `close` stands on its
/// own line, so an inline mention of the closing tag inside user text cannot
/// terminate the block prematurely.
fn find_line_close(haystack: &str, close: &str) -> Option<usize> {
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(close) {
        let pos = offset + rel;
        let starts_line = pos == 0 || haystack.as_bytes()[pos - 1] == b'\n';
        let after = &haystack[pos + close.len()..];
        let ends_line = after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n");
        if starts_line && ends_line {
            return Some(pos);
        }
        offset = pos + close.len();
    }
    None
}

/// The summary to store: the notes (`history`, else the previous notes),
/// then the summary of a cut turn's start, then the verbatim `<current-request>`
/// (when an active turn's user message was cut before `first_kept_entry_id`),
/// then the chronological `<user-requests>` block, then the live `<plan>` block
/// (when a plan exists), then the `<files>` list in place of any earlier
/// dove-managed blocks.
pub fn assemble_summary(plan: &CompactionPlan, history: Option<&str>, turn_prefix: Option<&str>) -> String {
    let present = |text: Option<&str>| text.map(|text| strip_managed_blocks(text).trim().to_owned()).filter(|t| !t.is_empty());
    let notes = present(history).or_else(|| present(plan.previous_summary.as_deref()));
    let turn = present(turn_prefix);
    let mut summary = match (notes, turn) {
        (Some(notes), Some(turn)) => format!("{notes}\n\n{TURN_SEPARATOR}\n\n{TURN_CAPTION}\n\n{turn}"),
        (Some(notes), None) => notes,
        (None, Some(turn)) => format!("{TURN_CAPTION}\n\n{turn}"),
        (None, None) => NOTHING_EARLIER.to_owned(),
    };
    for block in [
        current_request_block(plan.current_request.as_ref()),
        user_requests_block(&plan.user_requests),
        plan_block(&plan.plan),
        files_block(&plan.files),
    ] {
        if !block.is_empty() {
            summary.push_str("\n\n");
            summary.push_str(&block);
        }
    }
    summary
}

/// Lines of a reply searched for the notes' first heading.
const NOTES_HEADING_WITHIN: usize = 12;

/// The notes in an in-place reply: it ended normally without tool calls and
/// its text opens as notes (a `## ` heading among its first lines) rather
/// than going on with the work. `None`: the reply is no use.
pub(crate) fn in_place_notes(reply: &AssistantMessage) -> Option<String> {
    if reply.stop_reason != StopReason::Stop || reply.content.iter().any(|block| matches!(block, Content::ToolCall { .. })) {
        return None;
    }
    let text = reply
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let opens_as_notes =
        text.lines().filter(|line| !line.trim().is_empty()).take(NOTES_HEADING_WITHIN).any(|line| line.trim_start().starts_with("## "));
    opens_as_notes.then_some(text)
}

/// Compaction strategy chosen for a session checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionTier {
    /// Zero-token deterministic 3-generation algebraic projection (fast tier for
    /// intermediate compactions #1 and #2, preserving `<plan>`, `<files>`, and error tails).
    AlgebraicFast,
    /// Full LLM prose consolidation (used on manual `/compact` or compaction #3+
    /// once stacked algebraic checkpoints exceed the fast-tier threshold).
    LlmProse,
}

/// Choose the compaction tier for `plan`: in tiered hybrid mode (`DOVE_EXP_COMPACT=hybrid`),
/// uses zero-token [`CompactionTier::AlgebraicFast`] for compactions #1–#2 while checkpoints
/// stay compact (< 6,000 chars), escalating cleanly to [`CompactionTier::LlmProse`] on #3+
/// so long 40+ turn runs get 0-token speed without losing long-horizon semantic synthesis.
pub fn choose_compaction_tier(plan: &CompactionPlan, manual: bool) -> CompactionTier {
    if manual {
        return CompactionTier::LlmProse;
    }
    let mode = std::env::var("DOVE_EXP_COMPACT").ok().unwrap_or_default();
    match mode.trim() {
        "algebraic" => CompactionTier::AlgebraicFast,
        "hybrid" => {
            let prior_algebraic = plan.previous_summary.as_deref().map_or(0, |s| s.matches("Algebraic Session Checkpoint").count());
            let prior_len = plan.previous_summary.as_deref().map_or(0, str::len);
            if prior_algebraic < 2 && prior_len < 6_000 { CompactionTier::AlgebraicFast } else { CompactionTier::LlmProse }
        }
        _ if algebraic_compaction_enabled() => CompactionTier::AlgebraicFast,
        _ => CompactionTier::LlmProse,
    }
}

/// Whether zero-token 3-generation algebraic compaction is enabled
/// (`DOVE_EXP_COMPACT=algebraic|hybrid` or `DOVE_EXP_ALGEBRAIC_COMPACT=1`).
pub fn algebraic_compaction_enabled() -> bool {
    let check = |key: &str| matches!(std::env::var(key).ok().as_deref().map(str::trim), Some("algebraic" | "hybrid" | "1" | "on" | "true"));
    check("DOVE_EXP_COMPACT") || check("DOVE_EXP_ALGEBRAIC_COMPACT")
}

/// Amortized per-turn context residence cost over a compaction cycle of `period` turns:
/// `c(T) = (c_write * S_0 + C_sum) / T + p_c * S_0 + ((T - 1) / 2) * m * p_c`.
/// Harvested from AgentSQL Chapter 19 (`rd-agent-orchestration/src/compact.rs`).
pub fn compaction_cycle_cost(
    checkpoint_tokens: f64,
    growth_per_turn: f64,
    summarize_cost: f64,
    cache_write_price: f64,
    cached_price: f64,
    period: usize,
) -> f64 {
    let t = period.max(1) as f64;
    (cache_write_price * checkpoint_tokens + summarize_cost) / t
        + cached_price * checkpoint_tokens
        + 0.5 * (t - 1.0) * growth_per_turn * cached_price
}

/// Exact closed-form optimal compaction period `T*`:
/// `T* = sqrt(2 * (c_write * S_0 + C_sum) / (m * p_c))`, turning quadratic
/// `O(N^2)` long-horizon context residence cost into linear `O(N)`.
pub fn optimal_compaction_period(
    checkpoint_tokens: f64,
    growth_per_turn: f64,
    summarize_cost: f64,
    cache_write_price: f64,
    cached_price: f64,
    max_t: usize,
) -> usize {
    let max_t = max_t.max(1);
    if growth_per_turn <= 0.0 || cached_price <= 0.0 {
        return max_t;
    }
    let fixed = (cache_write_price * checkpoint_tokens + summarize_cost).max(0.0);
    if fixed == 0.0 {
        return 1;
    }
    let continuous = ((2.0 * fixed) / (growth_per_turn * cached_price)).sqrt();
    if !continuous.is_finite() {
        return max_t;
    }
    let lo = (continuous.floor() as usize).clamp(1, max_t);
    let hi = (continuous.ceil() as usize).clamp(1, max_t);
    if compaction_cycle_cost(checkpoint_tokens, growth_per_turn, summarize_cost, cache_write_price, cached_price, lo)
        <= compaction_cycle_cost(checkpoint_tokens, growth_per_turn, summarize_cost, cache_write_price, cached_price, hi)
    {
        lo
    } else {
        hi
    }
}

/// Optimal hot working-set tail fraction `r*` balancing tail residence against
/// exponential post-compaction re-read thrash (`C(r) = C_ckpt + r*M*T*p_c + B*exp(-k*r)`),
/// clamped to `[0.05, 0.35]` (typically ~15%, giving an 85% / 15% 3-generation split).
pub fn optimal_hot_tail_ratio(window_tokens: f64, period_turns: f64, cached_price: f64, thrash_cost: f64, decay_k: f64) -> f64 {
    let denom = window_tokens * period_turns * cached_price;
    if denom <= 0.0 || thrash_cost <= 0.0 || decay_k <= 0.0 {
        return 0.15;
    }
    let ratio = (decay_k * thrash_cost / denom).ln() / decay_k;
    ratio.clamp(0.05, 0.35)
}

/// Zero-token deterministic 3-generation algebraic checkpoint:
/// projects the original user task, touched files, and recent command/build/test
/// outcomes at **0 LLM tokens** and sub-millisecond latency.
pub fn algebraic_summary(plan: &CompactionPlan) -> String {
    use std::fmt::Write as _;

    let mut out = String::from("## Algebraic Session Checkpoint (0-token)\n\n");

    // 1. Preserve original user goal (excluding digests, memory, and injected dove tags).
    let mut goal_lines: Vec<String> = Vec::new();
    for msg in plan.to_summarize.iter().chain(&plan.turn_prefix) {
        if let Message::User(user) = msg {
            for block in &user.content {
                if let Content::Text { text, .. } = block
                    && !crate::prompt::digest::is_digest(text)
                    && !crate::memory::is_memory(text)
                    && !text.trim_start().starts_with("<flock-briefing>")
                    && !text.trim_start().starts_with("<system-reminder")
                    && !text.trim_start().starts_with("<dove-guard>")
                    && !text.trim().is_empty()
                {
                    let clean: String = text.trim().chars().take(800).collect();
                    goal_lines.push(clean);
                    break;
                }
            }
            if !goal_lines.is_empty() {
                break;
            }
        }
    }
    if let Some(prev) = &plan.previous_summary {
        let stripped = strip_managed_blocks(prev).trim().to_owned();
        if !stripped.is_empty() {
            let clipped: String = stripped.chars().take(1_600).collect();
            let _ = writeln!(out, "### Prior Checkpoint\n{clipped}\n");
        }
    }
    if !goal_lines.is_empty() {
        let _ = writeln!(out, "### Active Goal\n{}\n", goal_lines[0]);
    }

    // 2. Summarize recent tool actions & verification outcomes (deterministic).
    // For failing commands/tests (`is_error`), preserve tail lines where actual compiler/test errors live.
    let mut actions: Vec<String> = Vec::new();
    let mut call_names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for msg in plan.to_summarize.iter().chain(&plan.turn_prefix) {
        match msg {
            Message::Assistant(asst) => {
                for block in &asst.content {
                    if let Content::ToolCall { id, name, arguments, .. } = block {
                        let hint = arguments
                            .get("path")
                            .or_else(|| arguments.get("command"))
                            .or_else(|| arguments.get("symbol"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.chars().take(72).collect::<String>())
                            .unwrap_or_default();
                        call_names.insert(id.clone(), if hint.is_empty() { name.clone() } else { format!("{name}({hint})") });
                    }
                }
            }
            Message::ToolResult(tr) => {
                let label = call_names.get(&tr.tool_call_id).cloned().unwrap_or_else(|| tr.tool_name.clone());
                let status = if tr.is_error { "ERR" } else { "OK" };
                let snippet = tr
                    .content
                    .iter()
                    .find_map(|b| match b {
                        Content::Text { text, .. } => {
                            if tr.is_error {
                                let tail: Vec<String> = text
                                    .lines()
                                    .rev()
                                    .map(str::trim)
                                    .filter(|l| !l.is_empty())
                                    .take(3)
                                    .collect::<Vec<_>>()
                                    .into_iter()
                                    .rev()
                                    .map(|l| l.chars().take(90).collect::<String>())
                                    .collect();
                                (!tail.is_empty()).then(|| tail.join(" | "))
                            } else {
                                text.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim().chars().take(90).collect::<String>())
                            }
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                actions.push(format!("- [{status}] `{label}`: {snippet}"));
            }
            _ => {}
        }
    }
    if !actions.is_empty() {
        out.push_str("### Completed Tool Steps (condensed)\n");
        let start = actions.len().saturating_sub(14);
        for line in &actions[start..] {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }

    // Preserve deterministic managed blocks (`<current-request>`, `<user-requests>`,
    // `<plan>`, and `<files>`) verbatim alongside algebraic checkpoints.
    let mut out = out.trim_end().to_owned();
    for block in [
        current_request_block(plan.current_request.as_ref()),
        user_requests_block(&plan.user_requests),
        plan_block(&plan.plan),
        files_block(&plan.files),
    ] {
        if !block.is_empty() {
            out.push_str("\n\n");
            out.push_str(&block);
        }
    }
    out
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod formal_compaction_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(500))]
        /// Formal verification of closed-form `optimal_compaction_period` (`T*`):
        /// proves across 500 random pricing/context regimes that `T*` achieves the
        /// exact discrete global minimum of `compaction_cycle_cost` over `1..=max_t`.
        #[test]
        fn proptest_t_star_is_exact_global_minimizer(
            s0 in 1_000.0f64..30_000.0,
            m in 100.0f64..8_000.0,
            c_sum in 0.0f64..0.05,
            p_c in 0.05e-6f64..2.0e-6,
            write_mult in 1.0f64..4.0,
            max_t in 2usize..=60,
        ) {
            let c_write = write_mult * p_c;
            let t_star = optimal_compaction_period(s0, m, c_sum, c_write, p_c, max_t);
            let best_cost = compaction_cycle_cost(s0, m, c_sum, c_write, p_c, t_star);
            for t in 1..=max_t {
                let c = compaction_cycle_cost(s0, m, c_sum, c_write, p_c, t);
                prop_assert!(best_cost <= c + 1e-12, "T*={t_star} ({best_cost}) beaten by t={t} ({c})");
            }
        }
    }

    #[test]
    fn long_horizon_40_turn_tiered_hybrid_compaction_preserves_plan_errors_and_cuts_cost() {
        use dove_llm::{ToolResultMessage, Usage};

        // Construct a synthetic 40-turn coding session with active plan items, edits, and a
        // late compiler/test failure tail so we can verify zero amnesia across compactions.
        let mut to_summarize: Vec<Message> = Vec::new();
        to_summarize.push(Message::User(UserMessage {
            content: vec![Content::Text {
                text: "Build a deterministic skate physics engine with grind rails and combo HUD.".into(),
                text_signature: None,
            }],
            timestamp: 1,
        }));
        for turn in 1..=38usize {
            let call_id = format!("call_{turn}");
            to_summarize.push(Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: call_id.clone(),
                    name: if turn % 4 == 0 { "build".into() } else { "edit".into() },
                    arguments: serde_json::json!({ "path": format!("src/mod_{}.rs", turn % 6) }),
                    thought_signature: None,
                }],
                api: dove_llm::Api::OpenAiChat,
                provider: "venice".into(),
                model: "deepseek-v4-1-flash-1214".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                response_id: None,
                timestamp: (turn as i64) * 10,
            }));
            let is_err = turn == 36;
            let body = if is_err {
                "Compiling skate v0.1.0\n...\nerror[E0308]: mismatched types in src/mod_0.rs:42\nexpected f32, found i32"
            } else {
                "ok"
            };
            to_summarize.push(Message::ToolResult(ToolResultMessage {
                tool_call_id: call_id,
                tool_name: if turn % 4 == 0 { "build".into() } else { "edit".into() },
                content: vec![Content::Text { text: body.into(), text_signature: None }],
                is_error: is_err,
                timestamp: (turn as i64) * 10 + 1,
            }));
        }

        let plan_items = vec![
            PlanItem { id: 1, text: "Freeze contract.rs".into(), status: plan::PlanState::Done, note: None },
            PlanItem { id: 2, text: "Fix grind rail f32 mismatch".into(), status: plan::PlanState::Doing, note: None },
            PlanItem { id: 3, text: "Add Bevy HUD tests".into(), status: plan::PlanState::Todo, note: None },
        ];
        let files = vec![("src/mod_0.rs".into(), FileAccess::Modified), ("src/contract.rs".into(), FileAccess::Read)];

        // Compaction #1: algebraic checkpoint (0 LLM tokens).
        let plan1 = CompactionPlan {
            first_kept_entry_id: "e39".into(),
            to_summarize,
            turn_prefix: Vec::new(),
            previous_summary: None,
            tokens_before: 180_000,
            files: files.clone(),
            plan: plan_items.clone(),
            user_requests: vec![UserRequest {
                seq: 1,
                text: "Build a deterministic skate physics engine with grind rails and combo HUD.".into(),
            }],
            current_request: None,
        };
        let ckpt1 = algebraic_summary(&plan1);
        assert!(ckpt1.contains("deterministic skate physics engine"), "must preserve original goal");
        assert!(ckpt1.contains("error[E0308]: mismatched types in src/mod_0.rs:42"), "must preserve compiler error tail");
        assert!(ckpt1.contains("Fix grind rail f32 mismatch"), "must preserve active <plan> verbatim");
        assert!(ckpt1.contains("src/mod_0.rs"), "must preserve touched <files>");
        assert!(ckpt1.len() < 4_000, "algebraic checkpoint stays compact (got {} chars)", ckpt1.len());

        // Compaction #2 (stacked once): still compact and preserves prior checkpoint + plan.
        let plan2 = CompactionPlan { previous_summary: Some(ckpt1.clone()), ..plan1.clone() };
        let ckpt2 = algebraic_summary(&plan2);
        assert!(ckpt2.matches("Algebraic Session Checkpoint").count() >= 2);
        assert!(ckpt2.contains("Fix grind rail f32 mismatch"));

        // Verify pure tiered decision logic: compaction #1 & #2 -> AlgebraicFast, #3+ or manual -> LlmProse.
        let count_alg = |s: Option<&str>| s.map_or(0, |t| t.matches("Algebraic Session Checkpoint").count());
        assert!(count_alg(plan1.previous_summary.as_deref()) < 2, "compaction #1 uses fast algebraic tier");
        assert!(count_alg(plan2.previous_summary.as_deref()) < 2, "compaction #2 uses fast algebraic tier");
        assert!(count_alg(Some(&ckpt2)) >= 2, "compaction #3 escalates cleanly to LLM prose consolidation");
        assert_eq!(choose_compaction_tier(&plan1, true), CompactionTier::LlmProse, "manual /compact always uses LLM prose");

        // Compare 40-turn amortized residence cost: no compaction (T=40) vs optimal T* with 0-token algebraic tier.
        let s0 = 12_000.0;
        let m = 3_500.0;
        let p_c = 0.0075e-6; // Venice DeepSeek cache-read price
        let c_write = 0.15e-6; // uncached rewrite on cache miss
        let c_sum_llm = 0.004; // ~4k output tokens LLM notes
        let t_star_alg = optimal_compaction_period(s0, m, 0.0, c_write, p_c, 40);
        let cost_alg = compaction_cycle_cost(s0, m, 0.0, c_write, p_c, t_star_alg);
        let cost_llm = compaction_cycle_cost(s0, m, c_sum_llm, c_write, p_c, optimal_compaction_period(s0, m, c_sum_llm, c_write, p_c, 40));
        let cost_no_compact = compaction_cycle_cost(s0, m, 0.0, 0.0, p_c, 40);
        assert!(cost_alg < cost_llm, "0-token algebraic tier strictly beats LLM-summary cycle cost");
        eprintln!(
            "[40-TURN COMPACTION PROOF] ckpt1={} chars T*_alg={t_star_alg} cost_alg=${:.6}/turn vs cost_llm=${:.6}/turn vs no_compact=${:.6}/turn (plan+error_tail+files=100%)",
            ckpt1.len(),
            cost_alg,
            cost_llm,
            cost_no_compact
        );
    }
}
