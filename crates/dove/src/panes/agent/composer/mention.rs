//! `@name` offers: while the prompt is `@par` (an `@` first, no space
//! yet) the names starting `par` show over it, and a click completes it.

use gpui_kit::SharedString;

/// The names that start with what follows the `@`, any case, in the
/// given order; none once a space is typed or the name is whole.
pub(super) fn matches(text: &str, names: &[SharedString]) -> Vec<SharedString> {
    let Some(typed) = text.strip_prefix('@') else {
        return Vec::new();
    };
    if typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let typed = typed.to_lowercase();
    names
        .iter()
        .filter(|name| name.to_lowercase().starts_with(&typed) && !name.eq_ignore_ascii_case(&typed))
        .cloned()
        .collect()
}

/// The prompt once `name` is picked: `@name `, ready for the message.
pub(super) fn complete(name: &str) -> String {
    format!("@{name} ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn offers_the_names_an_at_starts() {
        let names: Vec<SharedString> = vec!["queue".into(), "frame-graph".into()];
        assert_eq!(matches("@q", &names), ["queue"]);
        assert_eq!(matches("@", &names), ["queue", "frame-graph"]);
        assert_eq!(matches("@FR", &names), ["frame-graph"]);
        assert!(matches("@queue", &names).is_empty());
        assert!(matches("@q hi", &names).is_empty());
        assert!(matches("q", &names).is_empty());
        assert_eq!(complete("queue"), "@queue ");
    }
}
