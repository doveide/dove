//! Steps that only write. A step whose calls all wrote files and succeeded
//! returned nothing the next one needed ("Created a.rs: 12 lines"), so a
//! following step that writes one more file could have gone with it: one
//! model request instead of two. The second such step in a row gets a hint
//! on its result, once a turn.

use dove_llm::Json;

use crate::tools::{edit, write};

/// The hint, appended to the step's last result.
pub(super) const HINT: &str = "Note: that step and the one before only wrote files. Files that don't depend on a result \
                               you're still waiting for go in one step: several calls in one reply, or one `write` \
                               with `files`.";

/// The files a step's calls write, when every call writes (`write`,
/// `edit`); `None` when one does anything else.
pub(super) fn written_files(calls: &[(String, String, Json)]) -> Option<Vec<String>> {
    if calls.is_empty() {
        return None;
    }
    let mut files = Vec::new();
    for (_, name, args) in calls {
        let paths = match name.as_str() {
            write::NAME => write::paths(args).into_iter().map(|path| path.trim().to_owned()).collect(),
            edit::NAME => edit::touched_paths(args),
            _ => return None,
        };
        for path in paths {
            if !files.contains(&path) {
                files.push(path);
            }
        }
    }
    Some(files)
}

/// What the turn's steps wrote so far.
#[derive(Debug, Default)]
pub(super) struct WriteSteps {
    /// The files of the previous step, when it only wrote and all of it
    /// succeeded.
    last: Option<Vec<String>>,
    hinted: bool,
}

impl WriteSteps {
    /// A step ran: the files it wrote, if writing is all it did
    /// ([`written_files`]), and whether every call succeeded. True when its
    /// result gets [`HINT`]: it wrote a single file, after a step that only
    /// wrote others, and the turn has had no hint yet.
    pub(super) fn step(&mut self, files: Option<Vec<String>>, succeeded: bool) -> bool {
        let files = files.filter(|_| succeeded);
        let hint = !self.hinted
            && match (&self.last, files.as_deref()) {
                (Some(before), Some([one])) => !before.is_empty() && !before.contains(one),
                _ => false,
            };
        self.hinted |= hint;
        self.last = files;
        hint
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn call(name: &str, args: Json) -> (String, String, Json) {
        ("id".into(), name.into(), args)
    }

    fn write(path: &str) -> Vec<(String, String, Json)> {
        vec![call("write", json!({ "path": path, "content": "x" }))]
    }

    #[test]
    fn a_second_single_file_write_step_in_a_row_gets_the_hint_once_a_turn() {
        let mut steps = WriteSteps::default();
        assert!(!steps.step(written_files(&write("a.rs")), true), "a first write step is fine");
        assert!(steps.step(written_files(&write("b.rs")), true));
        assert!(!steps.step(written_files(&write("c.rs")), true), "once a turn");
        let mut steps = WriteSteps::default();
        // An edit counts as a write; a step that also reads or runs doesn't.
        let edit = vec![call("edit", json!({ "path": "a.rs", "edits": [{ "old": "x", "new": "y" }] }))];
        let read = vec![call("write", json!({ "path": "a.rs", "content": "x" })), call("read", json!({ "path": "a.rs" }))];
        assert!(!steps.step(written_files(&read), true));
        assert!(!steps.step(written_files(&edit), true), "after a step that read");
        assert!(steps.step(written_files(&write("b.rs")), true), "after an edit-only step");
    }

    #[test]
    fn a_step_that_needed_the_previous_result_gets_no_hint() {
        let mut steps = WriteSteps::default();
        // The previous write failed: its result mattered.
        assert!(!steps.step(written_files(&write("a.rs")), false));
        assert!(!steps.step(written_files(&write("a.rs")), true));
        // The same file again: a fix after looking at what was written.
        assert!(!steps.step(written_files(&write("a.rs")), true));
        // Already batched: nothing to say.
        let both = vec![call("write", json!({ "files": [{ "path": "b.rs", "content": "" }, { "path": "c.rs", "content": "" }] }))];
        assert_eq!(written_files(&both), Some(vec!["b.rs".to_owned(), "c.rs".to_owned()]));
        assert!(!steps.step(written_files(&both), true));
        // A step that ran something in between.
        assert!(!steps.step(written_files(&[call("bash", json!({ "command": "cargo test" }))]), true));
        assert!(!steps.step(written_files(&write("d.rs")), true));
        // A new turn starts over.
        let mut steps = WriteSteps::default();
        assert!(!steps.step(written_files(&write("e.rs")), true));
    }
}
