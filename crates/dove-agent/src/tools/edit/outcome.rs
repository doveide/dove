//! Why an edit was refused: a message saying what to send next, and a
//! stable kind (`details.error_kind`) for loop detection.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: &'static str,
    pub message: String,
}

impl Failure {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    /// The message with `prefix` (`files[1]: `) before it.
    pub fn under(mut self, prefix: &str) -> Self {
        if !prefix.is_empty() && !self.message.starts_with(prefix) {
            self.message.insert_str(0, prefix);
        }
        self
    }
}

pub mod kind {
    /// Arguments that don't describe a change.
    pub const ARGS: &str = "edit_args";
    pub const NO_VERSION: &str = "no_version";
    pub const NO_EXPECT: &str = "no_expect";
    pub const NUMBERED: &str = "numbered_text";
    pub const NO_CHANGE: &str = "no_change";
    pub const NOT_FOUND: &str = "file_not_found";
    pub const EXISTS: &str = "file_exists";
    pub const NOT_TEXT: &str = "not_text";
    pub const IO: &str = "io";
    /// `expect` lines differ from the file (the version is current).
    pub const EXPECT_MISMATCH: &str = "expect_mismatch";
    /// The file changed since the cited version, and the lines changed with it.
    pub const STALE: &str = "stale_version";
    pub const OVERLAP: &str = "overlap";
    pub const NO_MATCH: &str = "no_match";
    pub const AMBIGUOUS_MATCH: &str = "ambiguous_match";
    pub const NO_SYMBOL: &str = "no_symbol";
    pub const AMBIGUOUS_SYMBOL: &str = "ambiguous_symbol";
    pub const CONFLICT: &str = "conflicting_changes";
    pub const WRITE_FAILED: &str = "write_failed";
    pub const TEAM_OVERLAP: &str = "team_overlap";
    pub const OWNERSHIP: &str = "ownership";
}
