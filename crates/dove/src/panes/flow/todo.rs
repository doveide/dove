//! `TODO.md` as the board's local backlog, for projects without GitHub
//! issues (and beside them when there are).
//!
//! Top-level task-list items are work items; checkbox items indented under
//! one are its checklist, other indented lines its description:
//!
//! ```markdown
//! ## Sprint 14
//! - [ ] KES-142: Batch queue submits per frame #render @wren
//!   Submit once per frame instead of once per command buffer.
//!   - [x] Collect buffers into pending_
//!   - [ ] Bench against main with the frame graph
//! ```
//!
//! An optional leading id (`KES-142:` or `[KES-142]`) names the item;
//! `#word` tags are its labels and `@name` its assignee. Edits rewrite only
//! the line they change.

/// The backlog file, at the repository root.
pub const FILE_NAME: &str = "TODO.md";

/// One work item of `TODO.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoEntry {
    /// 0-based line of the item's checkbox.
    pub line: usize,
    /// 1-based position among the file's items ("TODO-3" without an id).
    pub ordinal: usize,
    /// An explicit id, e.g. `KES-142`.
    pub id: Option<String>,
    pub title: String,
    pub done: bool,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub description: String,
    pub subtasks: Vec<Subtask>,
    /// The heading the item is under.
    pub section: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subtask {
    /// 0-based line of the checkbox.
    pub line: usize,
    pub text: String,
    pub done: bool,
}

impl TodoEntry {
    /// "KES-142", or "TODO-3" for an item without an id.
    pub fn display_id(&self) -> String {
        self.id.clone().unwrap_or_else(|| format!("TODO-{}", self.ordinal))
    }
}

/// A checkbox list line: its indent, whether it is checked, and its text.
fn checkbox(line: &str) -> Option<(usize, bool, &str)> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    let rest = rest.trim_start();
    let (done, text) = if let Some(text) = rest.strip_prefix("[ ]") {
        (false, text)
    } else if let Some(text) = rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]")) {
        (true, text)
    } else {
        return None;
    };
    Some((indent, done, text.trim()))
}

/// An id like `KES-142`: capitals and digits, a dash, digits.
fn is_id(token: &str) -> bool {
    let Some((key, number)) = token.split_once('-') else {
        return false;
    };
    !key.is_empty()
        && key.starts_with(|c: char| c.is_ascii_uppercase())
        && key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
}

/// Split an item's text into its id, title, labels and assignee.
fn split_title(text: &str) -> (Option<String>, String, Vec<String>, Option<String>) {
    let mut id = None;
    let mut rest = text;
    if let Some(first) = text.split_whitespace().next() {
        let bare = first.trim_start_matches('[').trim_end_matches([']', ':']);
        if is_id(bare) {
            id = Some(bare.to_string());
            rest = text[first.len()..].trim_start();
        }
    }
    let mut labels = Vec::new();
    let mut assignee = None;
    let mut words = Vec::new();
    for word in rest.split_whitespace() {
        if let Some(tag) = word.strip_prefix('#')
            && tag.starts_with(|c: char| c.is_alphabetic())
            && tag.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        {
            labels.push(tag.to_string());
        } else if let Some(name) = word.strip_prefix('@')
            && !name.is_empty()
            && assignee.is_none()
        {
            assignee = Some(name.to_string());
        } else {
            words.push(word);
        }
    }
    (id, words.join(" "), labels, assignee)
}

/// The work items of a `TODO.md`.
pub fn parse(text: &str) -> Vec<TodoEntry> {
    let mut entries: Vec<TodoEntry> = Vec::new();
    let mut section: Option<String> = None;
    // Whether the lines that follow still belong to the last item.
    let mut open = false;
    for (ix, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix('#')
            && (heading.starts_with('#') || heading.starts_with(' '))
        {
            section = Some(heading.trim_start_matches('#').trim().to_string());
            open = false;
            continue;
        }
        if let Some((indent, done, text)) = checkbox(line) {
            if indent < 2 {
                let (id, title, labels, assignee) = split_title(text);
                entries.push(TodoEntry {
                    line: ix,
                    ordinal: entries.len() + 1,
                    id,
                    title,
                    done,
                    labels,
                    assignee,
                    description: String::new(),
                    subtasks: Vec::new(),
                    section: section.clone(),
                });
                open = true;
            } else if open && let Some(entry) = entries.last_mut() {
                entry.subtasks.push(Subtask { line: ix, text: text.to_string(), done });
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        let indented = line.starts_with("  ") || line.starts_with('\t');
        match entries.last_mut() {
            Some(entry) if open && indented => {
                if !entry.description.is_empty() {
                    entry.description.push(' ');
                }
                entry.description.push_str(trimmed);
            }
            _ => open = false,
        }
    }
    entries
}

/// `text` with the checkbox on 0-based `line` set to `done`; `None` when that
/// line has no checkbox. Everything else, line endings included, is kept.
pub fn set_checked(text: &str, line: usize, done: bool) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut found = false;
    for (ix, raw) in text.split_inclusive('\n').enumerate() {
        if ix == line {
            let open = raw.find('[')?;
            let mark = raw.get(open..open + 3)?;
            if !matches!(mark, "[ ]" | "[x]" | "[X]") || checkbox(raw.trim_end_matches(['\r', '\n'])).is_none() {
                return None;
            }
            out.push_str(&raw[..open]);
            out.push_str(if done { "[x]" } else { "[ ]" });
            out.push_str(&raw[open + 3..]);
            found = true;
        } else {
            out.push_str(raw);
        }
    }
    found.then_some(out)
}

/// `text` with a new open item `title` (and `labels` as tags) appended
/// after the last item, or at the end.
pub fn append(text: &str, title: &str, labels: &[String]) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut item = format!("- [ ] {}", title.trim());
    for label in labels {
        item.push_str(" #");
        item.push_str(label);
    }
    let entries = parse(text);
    let Some(last) = entries.last() else {
        let mut out = text.to_string();
        if out.is_empty() {
            out.push_str("# TODO");
            out.push_str(newline);
            out.push_str(newline);
        } else if !out.ends_with('\n') {
            out.push_str(newline);
        }
        out.push_str(&item);
        out.push_str(newline);
        return out;
    };
    // After the last item's own lines (its description and checklist).
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut after = last.line + 1;
    while after < lines.len() {
        let line = lines[after].trim_end_matches(['\r', '\n']);
        let indented = line.starts_with("  ") || line.starts_with('\t');
        if !indented || line.trim().is_empty() {
            break;
        }
        after += 1;
    }
    let mut out = String::with_capacity(text.len() + item.len() + 2);
    for line in &lines[..after] {
        out.push_str(line);
    }
    if !out.ends_with('\n') {
        out.push_str(newline);
    }
    out.push_str(&item);
    out.push_str(newline);
    for line in &lines[after..] {
        out.push_str(line);
    }
    out
}

/// A short branch-name slug for `title`: lowercase words joined by dashes,
/// at most three words and 24 characters.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    let mut words = 0;
    for word in title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let word = word.to_lowercase();
        if !out.is_empty() && out.len() + 1 + word.len() > 24 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&word);
        words += 1;
        if words == 3 {
            break;
        }
    }
    if out.len() > 24 {
        out.truncate(24);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    const SAMPLE: &str = "# kestrel\n\n## Sprint 14\n- [ ] KES-142: Batch queue submits per frame #render @wren\n  Submit once per frame instead of once per command buffer.\n  Flush when the batch hits kMaxBatch.\n  - [x] Collect buffers into pending_\n  - [ ] Bench against main\n- [x] [KES-121] Ring buffer for upload staging #render\n\nNotes that are not items.\n- plain bullet\n- [ ] Fuzz the arena allocator #core\n";

    #[test]
    fn parses_items_checklists_and_tags() {
        let entries = parse(SAMPLE);
        assert_eq!(entries.len(), 3);
        let first = &entries[0];
        assert_eq!(first.id.as_deref(), Some("KES-142"));
        assert_eq!(first.title, "Batch queue submits per frame");
        assert_eq!(first.labels, ["render"]);
        assert_eq!(first.assignee.as_deref(), Some("wren"));
        assert_eq!(
            first.description,
            "Submit once per frame instead of once per command buffer. Flush when the batch hits kMaxBatch."
        );
        assert_eq!(first.subtasks.len(), 2);
        assert!(first.subtasks[0].done);
        assert_eq!(first.subtasks[1].line, 7);
        assert_eq!(first.section.as_deref(), Some("Sprint 14"));
        assert!(!first.done);

        assert_eq!(entries[1].id.as_deref(), Some("KES-121"));
        assert!(entries[1].done);
        assert_eq!(entries[1].title, "Ring buffer for upload staging");

        assert_eq!(entries[2].id, None);
        assert_eq!(entries[2].display_id(), "TODO-3");
        assert_eq!(entries[2].labels, ["core"]);
        assert!(entries[2].description.is_empty());
    }

    #[test]
    fn issue_numbers_are_not_labels() {
        let entries = parse("- [ ] Fix #12 crash on #startup\n");
        assert_eq!(entries[0].title, "Fix #12 crash on");
        assert_eq!(entries[0].labels, ["startup"]);
    }

    #[test]
    fn set_checked_rewrites_one_line_and_keeps_crlf() {
        let text = "- [ ] One\r\n  - [ ] sub\r\n- [x] Two\r\n";
        let out = set_checked(text, 1, true).unwrap();
        assert_eq!(out, "- [ ] One\r\n  - [x] sub\r\n- [x] Two\r\n");
        let out = set_checked(&out, 2, false).unwrap();
        assert_eq!(out, "- [ ] One\r\n  - [x] sub\r\n- [ ] Two\r\n");
        assert_eq!(set_checked(text, 9, true), None);
        assert_eq!(set_checked("plain [ ] text\n", 0, true), None);
    }

    #[test]
    fn append_goes_after_the_last_item() {
        let text = "# TODO\n- [ ] One\n  - [ ] sub\n\nFooter\n";
        let out = append(text, "Two", &["docs".into()]);
        assert_eq!(out, "# TODO\n- [ ] One\n  - [ ] sub\n- [ ] Two #docs\n\nFooter\n");
        assert_eq!(append("", "First", &[]), "# TODO\n\n- [ ] First\n");
        assert_eq!(append("Intro", "First", &[]), "Intro\n- [ ] First\n");
    }

    #[test]
    fn slugs_are_short() {
        assert_eq!(slug("Batch queue submits per frame"), "batch-queue-submits");
        assert_eq!(slug("GetOrder: 404 on sql.ErrNoRows!"), "getorder-404-on");
        assert_eq!(slug("Supercalifragilisticexpialidocious words"), "supercalifragilisticexpi");
    }
}
