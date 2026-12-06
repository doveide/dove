//! Sessions dove resumed by itself (Settings › Models & roles › Resume
//! interrupted agents) whose turn hasn't ended since: one empty file each,
//! `agent_dir/auto-resumed/<session>`.
//!
//! The mark is set before the Resume goes out and cleared when a turn of
//! the session ends. A session that comes back interrupted with its mark
//! still set was cut off again while it went on by itself, and what it ran
//! may be why dove went down: it isn't resumed by itself again, so a crash
//! can't repeat on every start before the user can step in.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The marks in one agent directory.
#[derive(Clone, Debug)]
pub struct AutoResumed {
    dir: PathBuf,
}

impl AutoResumed {
    /// The marks of `agent_dir` (see [`crate::native::agent_dir`]).
    pub fn new(agent_dir: &Path) -> Self {
        Self { dir: agent_dir.join("auto-resumed") }
    }

    fn path(&self, session: &str) -> PathBuf {
        self.dir.join(session)
    }

    /// `session` is going on by itself.
    pub fn mark(&self, session: &str) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(self.path(session), b"")
    }

    /// A turn of `session` ended.
    pub fn clear(&self, session: &str) {
        match fs::remove_file(self.path(session)) {
            Ok(()) => {},
            Err(error) if error.kind() == io::ErrorKind::NotFound => {},
            Err(error) => log::warn!("can't clear session {session}'s auto-resume mark: {error}"),
        }
    }

    /// Whether `session` went on by itself and no turn of it ended since.
    pub fn marked(&self, session: &str) -> bool {
        self.path(session).exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_lasts_until_it_is_cleared_and_is_one_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let marks = AutoResumed::new(dir.path());
        assert!(!marks.marked("s1"));
        marks.clear("s1");
        marks.mark("s1").unwrap();
        // As another process (the next start) finds it.
        let again = AutoResumed::new(dir.path());
        assert!(again.marked("s1") && !again.marked("s2"));
        again.clear("s1");
        assert!(!marks.marked("s1"));
    }
}
