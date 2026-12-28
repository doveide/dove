//! What a `/btw` side thread is told of itself, and how it stays synced with
//! its main task.
//!
//! A side thread forks the main task's full conversation (plan, tool calls, and
//! next steps included), so without an explicit boundary the model reads the
//! user's question as one more turn of that main task and tries to carry it on.
//!
//! Taking the strongest pieces of Codex's side-conversation design while
//! keeping Dove's prompt-cache discipline and live workspace awareness:
//! - An explicit `Side conversation boundary.` block sits strictly *before* the
//!   user's `/btw` question (inside the same user turn, stripped from visible
//!   chat bubbles, titles, and rewind text) — never modifying the cached system
//!   prefix on Default team chats.
//! - Everything before the boundary is unambiguously reference context only;
//!   subagents and flows are off-limits (and structurally blocked by runtime
//!   flow bypass + tool refusal); thorough read-only inspection is encouraged
//!   rather than forcing brief/shallow replies; mutations happen only when
//!   explicitly asked after the boundary.
//! - Before each `/btw` turn, a bounded, deduplicated `Main task live update`
//!   delta summarizes new main-task progress (bus status, active workers, flow
//!   run node states, and new turns/edits in SQLite since the fork or previous
//!   sync) so `/btw` never falls behind an active main task or conductor flow.

use std::fmt::Write as _;

use dove_llm::{Content, Message};

use super::{Agent, split_user_content, text_of};
use crate::{
    session::{Entry, EntryBody, SideThreadRecord, context::sent_from},
    tools::{PlanItem, plan},
};

/// Opening of the current side-conversation boundary block.
pub(crate) const BOUNDARY_OPEN: &str = "<system-reminder>\nSide conversation boundary.";

/// Opening of the live parent-progress update block.
pub(crate) const UPDATE_OPEN: &str = "<system-reminder>\nMain task live update";

/// Opening of the legacy `<flock-briefing>` side note (still recognized when
/// replaying older saved sessions).
const LEGACY_OPEN: &str = "<flock-briefing>\nSide thread: ";

/// The update once the user promoted the side thread into a standalone task.
pub(crate) const PROMOTED: &str = "<system-reminder>\nSide conversation update: the user promoted this side thread into a \
     standalone task of its own. The side-conversation boundary and single-agent limits no longer apply: this chat now \
     runs with its session flow and full tools, and the work asked for here is yours to carry on. The original main \
     task keeps what it had under way before this chat was forked.\n</system-reminder>";

/// Maximum size of a single live parent-progress delta block (in bytes).
const LIVE_UPDATE_MAX_BYTES: usize = 2_000;
/// Maximum number of parent entries summarized per live delta.
const LIVE_UPDATE_MAX_ITEMS: usize = 10;
/// Maximum length of a single entry excerpt inside a live delta.
const EXCERPT_CHARS: usize = 220;

/// Whether a leading `Content::Text` block in a user message is a runtime
/// side-thread boundary, promotion notice, or live parent-progress delta (and
/// therefore hidden from visible chat bubbles, titles, and rewind text).
pub(crate) fn is_side_block(text: &str) -> bool {
    text.starts_with(BOUNDARY_OPEN) || text.starts_with(UPDATE_OPEN) || text == PROMOTED || text.starts_with(LEGACY_OPEN)
}

/// The explicit side-conversation boundary and policy for a side thread of
/// `main` (its main task's bus name while open) and optional custom flow name.
fn boundary_note(main: Option<&str>, custom_flow: Option<&str>) -> String {
    let named = main.map(|name| format!(" (@{name})")).unwrap_or_default();
    let flow_hint = custom_flow.map(|name| format!(" (`{name}`)")).unwrap_or_default();
    let reach = main
        .map(|name| {
            format!(
                "\n- `agents` shows live status for @{name}. Only call `message` to contact @{name} if the user \
                 explicitly asks you to pass something on, or before an explicitly requested edit would touch files \
                 @{name} is changing."
            )
        })
        .unwrap_or_default();
    format!(
        "{BOUNDARY_OPEN}\n\n\
         Everything before this boundary is inherited history from the parent main task{named}. It is reference \
         context only — it is NOT your current task.\n\
         Only messages submitted after this boundary are active instructions for this `/btw` side conversation.\n\n\
         - Do not continue, execute, or complete any task, plan, next step, tool call, approval, edit, or open \
         request from before this boundary. Any tool calls, MCP calls, or outputs before this boundary happened in \
         the parent task and are reference-only.\n\
         - This `/btw` side thread runs as a single solo agent using this chat's own model and effort. Flows and \
         subagents are off-limits here: do not attempt to spawn, delegate to, or wait on subagents, even if the main \
         task ran a flow{flow_hint} or used subagents before this boundary.\n\
         - Give thorough, accurate, code-grounded answers. You may freely perform non-mutating inspection (`read`, \
         `search`, `files`, `lsp`, `graph`, `web`, and read-only `bash` checks that do not alter repository state) to \
         verify facts in the live workspace rather than guessing from stale history.\n\
         - Do not modify files, source, git state, permissions, configuration, issues, pull requests, or workspace \
         state unless the user explicitly asks for that change after this boundary. A question that discusses or \
         suggests an alternative gets an analysis and answer, not an unrequested mutation.\n\
         - If the user explicitly asks for a change in this side thread, keep it minimal, local to their request, and \
         avoid disrupting the main task.{reach}\n\
         </system-reminder>"
    )
}

/// Where the side thread's own entries begin in `branch`: after those it was
/// forked with.
pub(super) fn own_from(side: &SideThreadRecord, branch: &[Entry]) -> usize {
    let last = side.forked_entry_id.as_deref();
    last.and_then(|last| branch.iter().position(|entry| &*entry.id == last)).map_or(0, |at| at + 1)
}

/// The newest side-thread boundary or promotion block across `entries`
/// (inspecting every text block of each user message, since the boundary is
/// prepended inside the user turn).
fn told(entries: &[Entry]) -> Option<String> {
    entries.iter().rev().find_map(|entry| match &entry.body {
        EntryBody::Message { message: Message::User(user) } => user.content.iter().rev().find_map(|block| {
            let Content::Text { text, .. } = block else { return None };
            (text.starts_with(BOUNDARY_OPEN) || text == PROMOTED || text.starts_with(LEGACY_OPEN)).then(|| text.clone())
        }),
        _ => None,
    })
}

fn compact_excerpt(text: &str, max_chars: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (ix, ch) in collapsed.chars().enumerate() {
        if ix >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn summarize_parent_entries(entries: &[Entry]) -> Vec<String> {
    let mut lines = Vec::new();
    for entry in entries {
        let EntryBody::Message { message } = &entry.body else { continue };
        match message {
            Message::User(user) => {
                let (text, _) = split_user_content(&user.content);
                let trimmed = text.trim();
                if trimmed.is_empty()
                    || trimmed.starts_with("<flock-briefing>")
                    || trimmed.starts_with("<system-reminder>")
                    || trimmed.starts_with("<dove-guard>")
                {
                    continue;
                }
                lines.push(format!("User asked main task: \"{}\"", compact_excerpt(trimmed, EXCERPT_CHARS)));
            }
            Message::Assistant(reply) => {
                let mut tools = Vec::new();
                for block in &reply.content {
                    if let Content::ToolCall { name, arguments, .. } = block {
                        let target = arguments
                            .get("path")
                            .or_else(|| arguments.get("command"))
                            .or_else(|| arguments.get("agent"))
                            .and_then(|v| v.as_str())
                            .map(|s| compact_excerpt(s, 72));
                        match target {
                            Some(t) => tools.push(format!("{name}({t})")),
                            None => tools.push(name.clone()),
                        }
                    }
                }
                let prose = text_of(&reply.content);
                let prose = prose.trim();
                if !prose.is_empty() {
                    lines.push(format!("Main task replied: {}", compact_excerpt(prose, EXCERPT_CHARS)));
                } else if !tools.is_empty() {
                    let shown: Vec<_> = tools.into_iter().take(4).collect();
                    lines.push(format!("Main task ran: {}", shown.join(", ")));
                }
            }
            Message::ToolResult(res) if res.is_error => {
                let err = text_of(&res.content);
                let err = err.trim();
                if !err.is_empty() {
                    lines.push(format!("Main task tool `{}` failed: {}", res.tool_name, compact_excerpt(err, 140)));
                }
            }
            _ => {}
        }
    }
    if lines.len() > LIVE_UPDATE_MAX_ITEMS {
        let skipped = lines.len() - LIVE_UPDATE_MAX_ITEMS;
        let mut kept = vec![format!("({skipped} earlier main-task step(s) omitted)")];
        kept.extend(lines.into_iter().skip(skipped));
        kept
    } else {
        lines
    }
}

impl Agent {
    /// The side-conversation boundary or promotion note the next request needs:
    /// - Unpromoted side thread: injected before the user's prompt when none is
    ///   present in the active sent window (first turn, or after compaction).
    /// - Promoted side thread: emits the promotion update once so the model
    ///   knows it is now a standalone task.
    pub(super) fn side_note(&mut self) -> Option<String> {
        let side = self.side_thread.as_ref().filter(|_| !self.promotion_told)?;
        let branch = self.log.branch().ok()?;
        let own = own_from(side, &branch);
        if !side.is_unpromoted() {
            self.promotion_told = true;
            return told(&branch[own..]).filter(|last| last != PROMOTED).map(|_| PROMOTED.to_owned());
        }
        let flow = self.shared.flow();
        let main = (!flow.is_off()).then(|| side.root_session_id.as_deref().and_then(|root| self.flock.as_ref()?.lead_of(root))).flatten();
        let custom_flow = flow.is_custom().then_some(flow.flow.name.as_str());
        let note = boundary_note(main.as_deref(), custom_flow);
        match told(&branch[own.max(sent_from(&branch))..]) {
            // The main task closed since the boundary was written: what was said still holds.
            Some(_) if main.is_none() => None,
            Some(last) if last == note => None,
            _ => Some(note),
        }
    }

    /// Compact, bounded, deduplicated live delta of what the main task (and its
    /// flow nodes or subagents) has done since the fork or the previous `/btw`
    /// turn. Returns `None` when nothing has changed so idle side chats pay zero
    /// token overhead.
    pub(super) fn parent_live_update(&mut self) -> Option<String> {
        let side = self.side_thread.as_ref().filter(|s| s.is_unpromoted())?;
        let root = side.root_session_id.as_deref()?.to_owned();

        let bus_snap = self.flock.as_ref().and_then(|flock| flock.live_summary_of(&root));
        let mut status_lines = Vec::new();
        if let Some(snap) = &bus_snap {
            let mut head = format!("Status: @{} is {}", snap.lead_name, snap.status);
            if !snap.now.trim().is_empty() {
                let _ = write!(head, " (currently: {})", compact_excerpt(&snap.now, 120));
            }
            status_lines.push(head);
            if !snap.files.is_empty() {
                let files: Vec<&str> = snap.files.iter().take(10).map(String::as_str).collect();
                let more = if snap.files.len() > 10 { format!(" (+{} more)", snap.files.len() - 10) } else { String::new() };
                status_lines.push(format!("Files touched by main task: {}{more}", files.join(", ")));
            }
            if !snap.workers.is_empty() {
                let mut workers = Vec::new();
                for w in snap.workers.iter().take(8) {
                    let mut entry = format!("@{} ({}, {})", w.name, w.role, w.status);
                    if !w.files.is_empty() {
                        let wf: Vec<&str> = w.files.iter().take(3).map(String::as_str).collect();
                        let _ = write!(entry, " [{}]", wf.join(", "));
                    }
                    workers.push(entry);
                }
                status_lines.push(format!("Main task subagents: {}", workers.join("; ")));
            }
        }

        // Latest flow run node states (especially important for conductor-mode
        // flows whose work runs inside flow nodes rather than lead entries).
        if let Some(store) = self.log.store()
            && let Ok(Some(saved_run)) = store.last_flow_run(&root)
        {
            let mut nodes: Vec<(String, String)> = crate::flow::run::saved_nodes(&saved_run.nodes)
                .into_iter()
                .map(|(node, state)| (node.to_string(), format!("{state:?}").to_lowercase()))
                .collect();
            nodes.sort_by(|a, b| a.0.cmp(&b.0));
            if !nodes.is_empty() || saved_run.outcome.is_some() {
                let mut line = String::from("Main flow run:");
                if let Some(outcome) = &saved_run.outcome {
                    let _ = write!(line, " outcome={outcome}");
                } else {
                    line.push_str(" running");
                }
                if !nodes.is_empty() {
                    let summary: Vec<String> = nodes.into_iter().take(12).map(|(n, s)| format!("{n}={s}")).collect();
                    let _ = write!(line, " ({})", summary.join(", "));
                }
                status_lines.push(line);
            }
        }

        // New entries committed to the main task since the fork or previous sync.
        let mut activity_lines = Vec::new();
        if let Some(store) = self.log.store()
            && let Ok(parent_branch) = store.branch(&root)
        {
            if parent_branch.len() < self.parent_sync_seen {
                activity_lines.push("Main task rewound its conversation since the last update.".to_owned());
                self.parent_sync_seen = parent_branch.len();
            } else if parent_branch.len() > self.parent_sync_seen {
                let delta = &parent_branch[self.parent_sync_seen..];
                activity_lines = summarize_parent_entries(delta);
                self.parent_sync_seen = parent_branch.len();
            }
        }

        let status_digest = (!status_lines.is_empty()).then(|| status_lines.join("\n"));
        let status_changed = match (&self.last_parent_status, &status_digest) {
            (None, None) => false,
            (None, Some(_)) => {
                // Skip turn-1 noise when the main task is completely idle with
                // no active workers, files, or flow runs to report.
                bus_snap.as_ref().is_none_or(|snap| {
                    snap.status != "idle" || !snap.now.trim().is_empty() || !snap.files.is_empty() || !snap.workers.is_empty()
                }) || status_lines.len() > 1
            }
            (Some(prev), Some(curr)) => prev != curr,
            (Some(_), None) => true,
        };

        if !status_changed && activity_lines.is_empty() {
            return None;
        }
        self.last_parent_status = status_digest.clone();

        let mut body = format!("{UPDATE_OPEN} (reference context only — do not take over this work):\n");
        if let Some(status) = status_digest {
            body.push_str(&status);
            body.push('\n');
        }
        if !activity_lines.is_empty() {
            body.push_str("New activity since last sync:\n");
            for line in activity_lines {
                let _ = writeln!(body, "- {line}");
            }
        }
        if body.len() > LIVE_UPDATE_MAX_BYTES {
            let mut cut = LIVE_UPDATE_MAX_BYTES;
            while !body.is_char_boundary(cut) {
                cut -= 1;
            }
            body.truncate(cut);
            body.push_str("…\n");
        }
        body.push_str("</system-reminder>");
        Some(body)
    }

    /// The plan a side thread made itself, which is the one to keep as its
    /// chat is condensed: the plan it was forked with is the main task's.
    /// `None`: this is no side thread, or no longer one.
    pub(super) fn side_plan(&self, branch: &[Entry]) -> Option<Vec<PlanItem>> {
        let side = self.side_thread.as_ref().filter(|side| side.is_unpromoted())?;
        Some(plan::replay(&branch[own_from(side, branch)..]))
    }
}
