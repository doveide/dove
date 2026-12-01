//! The person at the computer: wherever they are drawn, the first letter of
//! their OS user name stands for them.

use std::sync::LazyLock;

use gpui_kit::SharedString;

/// The user's letter: their OS user name's first.
pub fn letter() -> SharedString {
    static LETTER: LazyLock<SharedString> = LazyLock::new(|| {
        first_letter(&std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default())
    });
    LETTER.clone()
}

/// "wren" → "W" ("?" for an empty name).
pub fn first_letter(name: &str) -> SharedString {
    name.trim()
        .chars()
        .next()
        .map_or_else(|| SharedString::new_static("?"), |c| c.to_uppercase().collect::<String>().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_name_stands_as_its_first_letter() {
        assert_eq!(first_letter("wren").as_ref(), "W");
        assert_eq!(first_letter(" émile").as_ref(), "É");
        assert_eq!(first_letter("  ").as_ref(), "?");
    }
}
