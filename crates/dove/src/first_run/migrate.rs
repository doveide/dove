//! Whether the first run is done, for a `settings.json` written before the
//! first run existed.

use serde_json::Value;

/// The `settings.json` key [`Settings::first_run_done`](crate::settings::Settings) is stored under.
pub const DONE_KEY: &str = "first_run_done";

/// Whether the stored settings `raw` mean the first run is already done:
/// the flag when it is stored, else (settings from before the first run
/// existed) whether a folder was ever opened. Someone who has opened a
/// folder in dove is an existing user and never sees the welcome; a
/// settings file without one (only a theme picked, say) still gets it.
pub fn first_run_done(raw: &Value) -> bool {
    match raw.get(DONE_KEY) {
        Some(stored) => stored.as_bool().unwrap_or(false),
        None => raw
            .get("last_folder")
            .and_then(Value::as_str)
            .is_some_and(|folder| !folder.trim().is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn existing_users_with_a_last_folder_are_done() {
        assert!(first_run_done(&json!({"theme": "Ivory", "last_folder": "C:\\code\\kestrel"})));
        assert!(first_run_done(&json!({"last_folder": "/home/me/src"})));
    }

    #[test]
    fn new_or_folderless_settings_still_get_the_first_run() {
        assert!(!first_run_done(&json!({})));
        assert!(!first_run_done(&json!({"theme": "Dusk"})));
        assert!(!first_run_done(&json!({"last_folder": null})));
        assert!(!first_run_done(&json!({"last_folder": ""})));
        assert!(!first_run_done(&json!({"last_folder": 3})));
    }

    #[test]
    fn a_stored_flag_wins_over_the_last_folder() {
        // Written by this version: a first launch saves the folder at once,
        // but the run isn't done until it ends.
        assert!(!first_run_done(&json!({"first_run_done": false, "last_folder": "C:\\code"})));
        assert!(first_run_done(&json!({"first_run_done": true})));
        // Hand-edited nonsense counts as not done.
        assert!(!first_run_done(&json!({"first_run_done": "yes", "last_folder": "C:\\code"})));
    }
}
