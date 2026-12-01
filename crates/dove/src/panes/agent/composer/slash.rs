//! The chat composer's slash commands: typed first in the prompt, they act
//! on the chat instead of going to the agent. While `/` and part of a
//! name is typed (no space yet) the commands it starts show over the
//! prompt, and a click completes one.
//!
//! - `/resume [text]`: the chat history, filtered by `text` as it is typed;
//!   Enter opens the highlighted chat.

/// Every command: its name and what it does.
pub(super) const COMMANDS: &[(&str, &str)] = &[("resume", "Resume an earlier chat")];

/// What follows `/resume` (trimmed, maybe empty) when the prompt is that
/// command; `None` for anything else (`/resumes`, text before it).
pub(super) fn resume_query(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("/resume")?;
    if rest.is_empty() {
        return Some("");
    }
    rest.starts_with(char::is_whitespace).then(|| rest.trim())
}

/// The commands whose name starts with what follows a leading `/`, while
/// no space is typed and the name isn't whole.
pub(super) fn matches(text: &str) -> Vec<(&'static str, &'static str)> {
    let Some(typed) = text.strip_prefix('/') else {
        return Vec::new();
    };
    if typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let typed = typed.to_lowercase();
    COMMANDS.iter().copied().filter(|(name, _)| name.starts_with(&typed) && *name != typed).collect()
}

/// The prompt once `name` is picked: `/name `, ready for its argument.
pub(super) fn complete(name: &str) -> String {
    format!("/{name} ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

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
    fn a_slash_offers_the_commands_it_starts() {
        assert_eq!(matches("/"), [("resume", "Resume an earlier chat")]);
        assert_eq!(matches("/RE"), [("resume", "Resume an earlier chat")]);
        assert!(matches("/resume").is_empty(), "whole");
        assert!(matches("/re x").is_empty());
        assert!(matches("/x").is_empty());
        assert!(matches("re").is_empty());
        assert_eq!(complete("resume"), "/resume ");
    }
}
