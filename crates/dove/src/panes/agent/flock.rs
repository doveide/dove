//! How a task's agents read in a line: what one is doing in words, its
//! model's short id and its colour, and a worker's result as its first
//! readable line.

use dove_agents::Subagent;
use gpui_kit::*;

use super::first_line;
use crate::{agents::is_running, theme::Tokens};

/// Agents still at it.
pub(crate) fn running_workers(subagents: &[Subagent]) -> usize {
    subagents.iter().filter(|agent| is_running(&agent.status)).count()
}

/// A model's short id as the frames show it: `anthropic/claude-opus-5-5`
/// → `opus-5-5`.
pub fn short_model(model: &str) -> String {
    let id = model.rsplit('/').next().unwrap_or(model);
    id.strip_prefix("claude-").unwrap_or(id).to_string()
}

/// What an agent's latest tool call (its title) says it is doing, in
/// words: `$ cargo test` → "running cargo test", `edit: src/a.rs` →
/// "editing src/a.rs", `read: src` → "reading src", `grep: x` → "searching
/// x", Flock's own tools by what they mean (`yield` → "reporting back",
/// `wait_agents: Budget` → "waiting for Budget"); any other title as it is.
pub fn humanize_activity(activity: &str) -> String {
    let activity = activity.trim();
    if let Some(command) = activity.strip_prefix("$ ") {
        return format!("running {}", command.trim());
    }
    let (name, subject) = match activity.split_once(": ") {
        Some((name, subject)) => (name.trim(), Some(subject.trim().trim_start_matches('@'))),
        None => (activity, None),
    };
    let doing = |verb: &str| subject.map_or_else(|| verb.to_string(), |subject| format!("{verb} {subject}"));
    match name {
        "yield" => "reporting back".into(),
        "plan" => "planning".into(),
        "message" => doing("messaging"),
        "ask_agent" => doing("asking"),
        "wait_agents" | "inbox" => subject.map_or_else(|| "waiting".into(), |on| format!("waiting for {on}")),
        "task" => "starting agents".into(),
        "edit" | "multi_edit" | "apply_patch" => doing("editing"),
        "write" => doing("writing"),
        "read" | "ls" => doing("reading"),
        "search" | "files" | "grep" | "glob" | "find" | "web_search" => doing("searching"),
        "fetch" | "web_fetch" | "web" => doing("fetching"),
        _ => activity.to_string(),
    }
}

/// The colour of agent `ix` (by its index among the subagents): clay, blue,
/// teal, amber, coral, green, then round again.
pub(crate) fn agent_color(ix: usize, t: &Tokens) -> Hsla {
    let palette = [t.accent, t.link, t.syntax.type_, t.warning, t.syntax.keyword, t.status_done];
    palette[ix % palette.len()]
}

/// The first readable line of `text`: a worker's result arrives wrapped in
/// `<agent-report from=… agent=…>` and `<output>` tags, which are dropped. A result
/// that is JSON (an agent may hand in structured data) reads as its summary
/// field, else its first text value. Lines with nothing to read (`{`, a
/// code fence) are passed over; with none left: "done".
pub(crate) fn plain_line(text: &str) -> String {
    // Only a result wrapped in tags loses them: `Vec<u8>` in plain text stays.
    let plain = if text.trim_start().starts_with('<') {
        let mut in_tag = false;
        let mut plain = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '<' if !in_tag => in_tag = true,
                '>' if in_tag => in_tag = false,
                _ if !in_tag => plain.push(c),
                _ => {}
            }
        }
        plain
    } else {
        text.to_owned()
    };
    let readable = |line: &str| line.chars().any(char::is_alphanumeric);
    let line = json_summary(plain.trim())
        .or_else(|| plain.lines().map(str::trim).find(|line| readable(line) && !line.starts_with("```")).map(str::to_owned));
    match line {
        Some(line) => line.chars().take(120).collect(),
        None => "done".to_string(),
    }
}

/// What a JSON result says in one line: its `summary` (or `result`,
/// `status`, `message`, `verdict`), else the first text value in it.
fn json_summary(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text.trim_start_matches("```json").trim_matches('`').trim()).ok()?;
    fn first_text(value: &serde_json::Value) -> Option<&str> {
        match value {
            serde_json::Value::String(text) if !text.trim().is_empty() => Some(text),
            serde_json::Value::Array(items) => items.iter().find_map(first_text),
            serde_json::Value::Object(fields) => fields.values().find_map(first_text),
            _ => None,
        }
    }
    let named = ["summary", "result", "status", "message", "verdict"]
        .iter()
        .find_map(|key| value.get(key).and_then(serde_json::Value::as_str).filter(|text| !text.trim().is_empty()));
    named.or_else(|| first_text(&value)).map(|text| first_line(text).to_string())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn activities_and_models_read_as_the_frame_does() {
        assert_eq!(humanize_activity("yield"), "reporting back");
        assert_eq!(humanize_activity("plan"), "planning");
        assert_eq!(humanize_activity("message: @Reviewer"), "messaging Reviewer");
        assert_eq!(humanize_activity("ask_agent"), "asking");
        assert_eq!(humanize_activity("wait_agents"), "waiting");
        assert_eq!(humanize_activity("task"), "starting agents");
        assert_eq!(humanize_activity("read: src"), "reading src");
        assert_eq!(humanize_activity("edit: src/csv.rs"), "editing src/csv.rs");
        assert_eq!(humanize_activity("write: tests/cli.rs"), "writing tests/cli.rs");
        assert_eq!(humanize_activity("grep: over_budget"), "searching over_budget");
        assert_eq!(humanize_activity("$ cargo test --test json"), "running cargo test --test json");
        assert_eq!(humanize_activity("Reading the docs"), "Reading the docs");
        assert_eq!(short_model("anthropic/claude-opus-5-5"), "opus-5-5");
        assert_eq!(short_model("claude-opus-5-5"), "opus-5-5");
        assert_eq!(short_model("openai/gpt-5"), "gpt-5");
    }

    #[test]
    fn a_result_reads_as_its_first_readable_line() {
        let wrapped = |output: &str| format!("<agent-report from=\"Server\" agent=\"worker\">\n<output>\n{output}\n</output>\n</agent-report>");
        // A JSON result reads as its summary, else its first text value.
        assert_eq!(plain_line(&wrapped("{\n  \"summary\": \"Server routes done\",\n  \"files\": [\"a.rs\"]\n}")), "Server routes done");
        assert_eq!(plain_line(&wrapped("{\n  \"files\": [\"src/api.rs\"],\n  \"ok\": true\n}")), "src/api.rs");
        assert_eq!(plain_line(&wrapped("```json\n{\"status\": \"blocked on the schema\"}\n```")), "blocked on the schema");
        // Lines with nothing to read are passed over; prose stays as it is.
        assert_eq!(plain_line(&wrapped("```\n\nAdded the icons to web/src/icons.rs.")), "Added the icons to web/src/icons.rs.");
        assert_eq!(plain_line("writing Vec<u8> buffers"), "writing Vec<u8> buffers");
        assert_eq!(plain_line(&wrapped("{}")), "done");
        // The footer's line as a worker's result posts it: the tag with
        // its attributes on one line, the output on the next.
        let posted = "<agent-report from=\"Server\" agent=\"worker\" model=\"anthropic/claude-opus-5-5\" status=\"done\" took=\"9m 00s\">\n\
                      <output>\nServer: the routes answer under /api.\nDetails follow.\n</output>\n</agent-report>";
        assert_eq!(plain_line(posted), "Server: the routes answer under /api.");
        // A plain message stays as it is.
        assert_eq!(plain_line("Can you check the schema?\nThanks"), "Can you check the schema?");
    }
}
