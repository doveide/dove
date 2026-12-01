//! Session titles: a short request after the first turn, answered as
//! `<title>…</title>` (or `<title/>` when there is nothing to name).

use dove_llm::{Content, Message, UserMessage};

/// The only system block of a title request; fakes in tests recognize the
/// request by it.
pub const TITLE_PROMPT: &str = include_str!("../prompt/templates/title-system.md");

/// The user message of a title request: the session's first prompt.
pub fn title_messages(first_user_text: &str) -> Vec<Message> {
    vec![Message::User(UserMessage {
        content: vec![Content::Text { text: first_user_text.to_owned(), text_signature: None }],
        timestamp: 0,
    })]
}

/// Quote characters a model may wrap a title in.
const QUOTES: &[char] = &['"', '\'', '`', '\u{201c}', '\u{201d}'];
/// Punctuation a title does not end with.
const CLOSING_PUNCTUATION: &[char] = &['.', '!', '?', ',', ';', ':'];

/// The title in `reply`: the text of its first `<title>…</title>` pair,
/// unquoted, without closing punctuation, whitespace collapsed. `None` for
/// no pair, `<title/>`, or nothing left.
pub fn parse_title(reply: &str) -> Option<String> {
    let start = reply.find("<title>")? + "<title>".len();
    let end = start + reply[start..].find("</title>")?;
    let inner = reply[start..end].trim().trim_matches(QUOTES).trim();
    let inner = inner.trim_end_matches(CLOSING_PUNCTUATION).trim_end().trim_matches(QUOTES);
    let title = inner.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn titles_come_out_of_their_tags_clean() {
        assert_eq!(parse_title("<title>Fix the login redirect</title>").as_deref(), Some("Fix the login redirect"));
        assert_eq!(
            parse_title("Sure.\n<title>  \"Add  dark\n mode toggle.\"  </title>\nanything").as_deref(),
            Some("Add dark mode toggle")
        );
        assert_eq!(parse_title("<title>\u{201c}Speed up builds\u{201d}?</title>").as_deref(), Some("Speed up builds"));
        assert_eq!(parse_title("<title>`Port parser`</title>").as_deref(), Some("Port parser"));
        assert_eq!(parse_title("<title>Trim logs</title> <title>Other</title>").as_deref(), Some("Trim logs"));
    }

    #[test]
    fn nothing_to_name_gives_no_title() {
        assert_eq!(parse_title("<title/>"), None);
        assert_eq!(parse_title("<title>   </title>"), None);
        assert_eq!(parse_title("<title>\"...\"</title>"), None);
        assert_eq!(parse_title("Fix the login redirect"), None);
        assert_eq!(parse_title("<title>unterminated"), None);
    }

    #[test]
    fn the_request_is_the_first_prompt_alone() {
        let messages = title_messages("make the build faster");
        assert_eq!(messages.len(), 1);
        let Message::User(user) = &messages[0] else { panic!() };
        assert_eq!(user.content, vec![Content::Text { text: "make the build faster".into(), text_signature: None }]);
    }
}
