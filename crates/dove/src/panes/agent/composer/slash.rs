//! The chat composer's slash commands: built-in chat actions (`/resume`,
//! `/compact`), Agent Skills (`SKILL.md`), custom command/prompt templates
//! discovered from Dove and other tools (Claude Code, Codex, Cursor,
//! Gemini CLI, Copilot, OpenCode, `DOVE_COMMAND_DIRS`), and connected MCP
//! servers' prompts.
//!
//! While `/` and a command prefix are typed (at the start of the prompt for
//! all commands, or at the start of any word mid-prompt for skills — with no
//! space yet and not an active `/resume` history filter) the grouped popup
//! opens above the prompt with fuzzy matching, keyboard navigation
//! (`Up`/`Down`, `Enter`/`Tab`, `Esc`), source badges, argument hints, and a
//! side description pane.

use std::ops::Range;

use dove_agent::prompt::{CommandKind, SlashCommand};

/// Group display order in the slash popup.
const GROUP_ORDER: &[&str] =
    &["Commands", "Skills", "Dove", "Claude Code", "Codex", "Cursor", "Gemini CLI", "Copilot", "OpenCode", "Custom", "MCP"];

/// What follows `/resume` (trimmed, maybe empty) when the prompt is that
/// command; `None` for anything else (`/resumes`, text before it).
pub(super) fn resume_query(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("/resume")?;
    if rest.is_empty() {
        return Some("");
    }
    rest.starts_with(char::is_whitespace).then(|| rest.trim())
}

/// What follows `/btw` (trimmed, maybe empty) when the prompt is that
/// command; `None` for anything else (`/btws`, text before it).
pub(super) fn btw_query(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("/btw")?;
    if rest.is_empty() {
        return Some("");
    }
    rest.starts_with(char::is_whitespace).then(|| rest.trim())
}

/// The `/…` token currently being edited at the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActiveSlash<'a> {
    /// Text after `/` up to the caret (used as the fuzzy filter query).
    pub query: &'a str,
    /// Byte range covering `/<token>` (up to the next whitespace), replaced
    /// when a command or skill is completed.
    pub range: Range<usize>,
    /// `true` when `/` starts the prompt (only whitespace before it): all
    /// commands, skills, templates, and MCP prompts are offered. `false`
    /// mid-prompt (e.g. `using /`): only skills are offered.
    pub at_start: bool,
}

/// The `/…` token being edited at UTF-8 byte offset `cursor` (when not in
/// `/resume` chat-history mode). Rejects paths containing a second `/`
/// (e.g. `/usr/local/bin`) and mid-word slashes (e.g. `crates/dove`).
pub(super) fn active_token(text: &str, cursor: usize) -> Option<ActiveSlash<'_>> {
    if resume_query(text).is_some() {
        return None;
    }
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let token_start = text[..cursor].rfind(char::is_whitespace).map_or(0, |idx| idx + text[idx..].chars().next().map_or(1, char::len_utf8));
    let query = text[token_start..cursor].strip_prefix('/')?;
    let token_end = text[cursor..].find(char::is_whitespace).map_or(text.len(), |rel| cursor + rel);
    if text[token_start + 1..token_end].contains('/') {
        return None;
    }
    let at_start = text[..token_start].trim().is_empty();
    Some(ActiveSlash { query, range: token_start..token_end, at_start })
}

/// Split a submitted `/command [args…]` prompt into `(name, raw_args)`.
/// Returns `None` when `text` doesn't start with a slash command token.
pub(super) fn parse_invocation(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    match rest.find(char::is_whitespace) {
        Some(idx) => {
            let name = &rest[..idx];
            let args = rest[idx..].trim();
            (!name.is_empty()).then_some((name, args))
        }
        None => Some((rest, "")),
    }
}

/// Fuzzy subsequence score of `query` against `candidate` (higher is better).
/// Both strings are compared case-insensitively.
pub(super) fn fuzzy_score(query: &str, candidate: &str) -> Option<u32> {
    let q: Vec<char> = query.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(1);
    }
    let c: Vec<char> = candidate.to_lowercase().chars().collect();
    if q.len() > c.len() {
        return None;
    }
    // Exact match.
    if q == c {
        return Some(10_000);
    }
    // Exact prefix match.
    if c.starts_with(&q) {
        return Some(8_000u32.saturating_sub((c.len() - q.len()) as u32));
    }
    // Exact prefix of a segment after `:`, `-`, `_`, `/`, or space.
    for (idx, &ch) in c.iter().enumerate() {
        let is_boundary = idx > 0 && matches!(c[idx - 1], ':' | '-' | '_' | '/' | ' ');
        if is_boundary && c[idx..].starts_with(&q) {
            return Some(6_500u32.saturating_sub(idx as u32 * 4).saturating_sub((c.len() - q.len()) as u32));
        }
        let _ = ch;
    }
    // Contiguous substring match.
    if let Some(pos) = c.windows(q.len()).position(|w| w == q.as_slice()) {
        return Some(5_000u32.saturating_sub(pos as u32 * 5).saturating_sub((c.len() - q.len()) as u32));
    }
    // Fuzzy subsequence with consecutive + boundary bonuses.
    let mut qi = 0usize;
    let mut prev_match: Option<usize> = None;
    let mut score: u32 = 2_000;
    for (ci, &ch) in c.iter().enumerate() {
        if ch == q[qi] {
            if ci == 0 || matches!(c[ci - 1], ':' | '-' | '_' | '/' | ' ') {
                score += 60;
            }
            if prev_match.is_some_and(|prev| prev + 1 == ci) {
                score += 45;
            } else if let Some(prev) = prev_match {
                score = score.saturating_sub((ci - prev) as u32 * 3);
            }
            prev_match = Some(ci);
            qi += 1;
            if qi == q.len() {
                return Some(score.saturating_sub((c.len() - q.len()) as u32));
            }
        }
    }
    None
}

fn score_command(query: &str, cmd: &SlashCommand) -> Option<u32> {
    let best_name = fuzzy_score(query, &cmd.invoke_name)
        .into_iter()
        .chain(fuzzy_score(query, &cmd.name).map(|s| s.saturating_sub(50)))
        .chain(fuzzy_score(query, &cmd.qualified_name).map(|s| s.saturating_sub(80)))
        .max();
    if let Some(score) = best_name {
        return Some(score + 200);
    }
    let best_meta = fuzzy_score(query, &cmd.group)
        .map(|s| s / 2)
        .into_iter()
        .chain(fuzzy_score(query, &cmd.source).map(|s| s / 2))
        .chain(fuzzy_score(query, &cmd.description).map(|s| s / 4))
        .max();
    best_meta.filter(|&s| s >= 450)
}

fn group_rank(group: &str) -> usize {
    GROUP_ORDER.iter().position(|g| *g == group).unwrap_or(GROUP_ORDER.len())
}

/// The commands offered by `/` at `cursor` in `text`, fuzzy-matched and ordered
/// by group. At the start of the prompt all catalog items are eligible;
/// mid-prompt only Agent Skills are offered.
pub(super) fn matches_at(text: &str, cursor: usize, catalog: &[SlashCommand]) -> Vec<SlashCommand> {
    let Some(active) = active_token(text, cursor) else {
        return Vec::new();
    };
    let eligible = |cmd: &&SlashCommand| active.at_start || matches!(cmd.kind, CommandKind::Skill { .. });
    if active.query.is_empty() {
        let mut out: Vec<SlashCommand> = catalog.iter().filter(eligible).cloned().collect();
        out.sort_by(|a, b| group_rank(&a.group).cmp(&group_rank(&b.group)).then_with(|| a.group.cmp(&b.group)));
        return out;
    }
    let mut scored: Vec<(u32, usize, &SlashCommand)> = catalog
        .iter()
        .enumerate()
        .filter(|(_, cmd)| eligible(cmd))
        .filter_map(|(idx, cmd)| score_command(active.query, cmd).map(|score| (score, idx, cmd)))
        .collect();

    // Rank groups by their highest-scoring item so the most relevant group
    // surfaces first while keeping items neatly grouped together.
    let mut best_group_score: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
    for &(score, _, cmd) in &scored {
        best_group_score.entry(cmd.group.as_str()).and_modify(|best| *best = (*best).max(score)).or_insert(score);
    }

    scored.sort_by(|(sa, ia, ca), (sb, ib, cb)| {
        let ga = best_group_score.get(ca.group.as_str()).copied().unwrap_or(0);
        let gb = best_group_score.get(cb.group.as_str()).copied().unwrap_or(0);
        gb.cmp(&ga)
            .then_with(|| group_rank(&ca.group).cmp(&group_rank(&cb.group)))
            .then_with(|| ca.group.cmp(&cb.group))
            .then_with(|| sb.cmp(sa))
            .then_with(|| ia.cmp(ib))
    });
    scored.into_iter().map(|(_, _, cmd)| cmd.clone()).collect()
}

/// Partition flat matched commands into contiguous `(group_name, [(flat_index, &cmd)])`
/// sections for rendering the grouped popup.
pub(super) fn grouped(items: &[SlashCommand]) -> Vec<(&str, Vec<(usize, &SlashCommand)>)> {
    let mut groups: Vec<(&str, Vec<(usize, &SlashCommand)>)> = Vec::new();
    for (idx, cmd) in items.iter().enumerate() {
        if let Some((last_group, entries)) = groups.last_mut()
            && *last_group == cmd.group.as_str()
        {
            entries.push((idx, cmd));
        } else {
            groups.push((cmd.group.as_str(), vec![(idx, cmd)]));
        }
    }
    groups
}

/// The prompt once `name` is picked from the start of an empty prompt: `/name `.
pub(super) fn complete(name: &str) -> String {
    format!("/{name} ")
}

/// Replace `range` (an active `/<token>` span in `text`) with `/<name> `,
/// returning `(new_text, new_caret)`. Avoids inserting a duplicate space when
/// horizontal whitespace already follows `range`.
pub(super) fn complete_at(text: &str, range: Range<usize>, name: &str) -> (String, usize) {
    let before = &text[..range.start];
    let after = &text[range.end..];
    if after.starts_with(' ') || after.starts_with('\t') {
        let ws_len = after.chars().next().map_or(1, char::len_utf8);
        let out = format!("{before}/{name}{after}");
        let caret = range.start + 1 + name.len() + ws_len;
        (out, caret)
    } else {
        let out = format!("{before}/{name} {after}");
        let caret = range.start + 1 + name.len() + 1;
        (out, caret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_agent::prompt::{CommandKind, CommandScope, builtin_commands};
    use std::path::PathBuf;

    fn sample_catalog() -> Vec<SlashCommand> {
        let mut cmds = builtin_commands();
        cmds.push(SlashCommand {
            name: "review".into(),
            qualified_name: "claude:review".into(),
            invoke_name: "review".into(),
            description: "Review staged changes".into(),
            argument_hint: Some("[focus]".into()),
            group: "Claude Code".into(),
            source: "project".into(),
            source_prefix: "claude".into(),
            scope: CommandScope::Project,
            kind: CommandKind::Template { path: PathBuf::from(".claude/commands/review.md"), body: "Review $ARGUMENTS".into() },
            has_shell_injection: false,
        });
        cmds.push(SlashCommand {
            name: "git:commit".into(),
            qualified_name: "gemini:git:commit".into(),
            invoke_name: "git:commit".into(),
            description: "Draft a conventional commit".into(),
            argument_hint: None,
            group: "Gemini CLI".into(),
            source: "project".into(),
            source_prefix: "gemini".into(),
            scope: CommandScope::Project,
            kind: CommandKind::Template { path: PathBuf::from(".gemini/commands/git/commit.toml"), body: "Commit {{args}}".into() },
            has_shell_injection: false,
        });
        cmds.push(SlashCommand {
            name: "release".into(),
            qualified_name: "skill:release".into(),
            invoke_name: "release".into(),
            description: "Cut a release".into(),
            argument_hint: None,
            group: "Skills".into(),
            source: "global".into(),
            source_prefix: "skill".into(),
            scope: CommandScope::Global,
            kind: CommandKind::Skill { path: PathBuf::from("/skills/release/SKILL.md") },
            has_shell_injection: false,
        });
        cmds
    }

    #[test]
    fn resume_takes_what_follows_it_as_the_filter() {
        assert_eq!(resume_query("/resume"), Some(""));
        assert_eq!(resume_query("/resume "), Some(""));
        assert_eq!(resume_query("/resume  discord bot "), Some("discord bot"));
        assert_eq!(resume_query("  /resume x"), Some("x"));
        assert_eq!(resume_query("/resumes"), None);
        assert_eq!(resume_query("please /resume"), None);
        assert_eq!(resume_query("resume"), None);
    }

    #[test]
    fn btw_takes_what_follows_it_as_the_question() {
        assert_eq!(btw_query("/btw"), Some(""));
        assert_eq!(btw_query("/btw "), Some(""));
        assert_eq!(btw_query("/btw why does store.rs use IMMEDIATE? "), Some("why does store.rs use IMMEDIATE?"));
        assert_eq!(btw_query("  /btw quick check"), Some("quick check"));
        assert_eq!(btw_query("/btws"), None);
        assert_eq!(btw_query("please /btw"), None);
        assert_eq!(btw_query("btw"), None);
    }

    #[test]
    fn fuzzy_matching_ranks_prefixes_segments_and_subsequences() {
        let catalog = sample_catalog();
        let at_end = |text: &str| matches_at(text, text.len(), &catalog);
        assert_eq!(at_end("/").len(), 6);
        assert!(at_end("/resume").is_empty(), "resume opens history list");
        assert_eq!(at_end("/bt")[0].invoke_name, "btw");
        assert!(at_end("/review foo").is_empty(), "space ends completion");
        assert!(at_end("review").is_empty());

        let gc = at_end("/gc");
        assert_eq!(gc[0].invoke_name, "git:commit");

        let rev = at_end("/rev");
        assert_eq!(rev[0].invoke_name, "review");

        let cmp = at_end("/comp");
        assert_eq!(cmp[0].invoke_name, "compact");

        assert_eq!(complete("review"), "/review ");
    }

    #[test]
    fn mid_prompt_slash_offers_only_skills_and_completes_in_place() {
        let catalog = sample_catalog();

        // `using /` offers only Skills (not built-ins or templates).
        let mid = matches_at("using /", "using /".len(), &catalog);
        assert_eq!(mid.iter().map(|c| c.invoke_name.as_str()).collect::<Vec<_>>(), ["release"]);

        // Non-skill commands don't match mid-prompt.
        assert!(matches_at("using /comp", "using /comp".len(), &catalog).is_empty());
        assert!(matches_at("using /rev", "using /rev".len(), &catalog).is_empty());

        // Mid-word slashes and Unix paths do not trigger.
        assert!(active_token("crates/dove/src", "crates/dove/src".len()).is_none());
        assert!(active_token("open /usr/local", "open /usr/local".len()).is_none());
        assert!(active_token("open /usr/local", "open /usr".len()).is_none());

        // Caret inside a mid-sentence `/rel` token finds the full token range and completes without double spaces.
        let prompt = "ship using /rel soon";
        let active = active_token(prompt, "ship using /rel".len()).unwrap();
        assert_eq!(active.query, "rel");
        assert_eq!(active.range, 11..15);
        assert!(!active.at_start);
        assert_eq!(complete_at(prompt, active.range, "release"), ("ship using /release soon".into(), 20));

        // At end of prompt, appends a trailing space.
        assert_eq!(complete_at("using /rel", 6..10, "release"), ("using /release ".into(), 15));
    }

    #[test]
    fn parses_invocations_with_and_without_arguments() {
        assert_eq!(parse_invocation("/compact"), Some(("compact", "")));
        assert_eq!(parse_invocation("  /review   src/lib.rs --strict "), Some(("review", "src/lib.rs --strict")));
        assert_eq!(parse_invocation("/git:commit fix bug"), Some(("git:commit", "fix bug")));
        assert_eq!(parse_invocation("/"), None);
        assert_eq!(parse_invocation("hello /review"), None);
    }
}
