//! Which dove process has a session open.
//!
//! A session's agents live in the process that runs it. A second process
//! opening the same chat (another dove started beside the first, `flock
//! --resume`) finds them saved as `running` and can't tell them from agents
//! a crash cut off, unless it knows the first process is alive. So a
//! process holds an exclusive lock on `agent_dir/open/<session>.lock` for
//! as long as it has the session open: the system drops the lock when the
//! process dies, however it dies, and a process id that was used again
//! never passes for the owner.
//!
//! The lock is the process's, not one session object's: opening a chat
//! again in the process that holds it is the same owner.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
};

/// The locks this process holds, with how many sessions hold each.
static HELD: LazyLock<Mutex<HashMap<PathBuf, (File, usize)>>> = LazyLock::new(Mutex::default);

/// Another live process has the session open.
#[derive(Debug, PartialEq)]
pub(crate) struct Elsewhere;

/// The session is this process's until this is dropped.
#[derive(Debug)]
pub(crate) struct Owned {
    /// `None`: nothing could be locked there, so nothing is held.
    path: Option<PathBuf>,
}

/// The file whose lock says `session` is open.
pub(crate) fn lock_path(agent_dir: &Path, session: &str) -> PathBuf {
    agent_dir.join("open").join(format!("{session}.lock"))
}

/// Take `session` for this process. Where the folder can't hold a lock
/// (read-only, a filesystem without them) the session is opened as it
/// always was.
pub(crate) fn own(agent_dir: &Path, session: &str) -> Result<Owned, Elsewhere> {
    let path = lock_path(agent_dir, session);
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, count)) = held.get_mut(&path) {
        *count += 1;
        return Ok(Owned { path: Some(path) });
    }
    let opened = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| OpenOptions::new().create(true).truncate(false).write(true).open(&path));
    let file = match opened {
        Ok(file) => file,
        Err(error) => {
            log::warn!("can't mark session {session} as open ({}): {error}", path.display());
            return Ok(Owned { path: None });
        },
    };
    match file.try_lock() {
        Ok(()) => {
            held.insert(path.clone(), (file, 1));
            Ok(Owned { path: Some(path) })
        },
        Err(TryLockError::WouldBlock) => Err(Elsewhere),
        Err(TryLockError::Error(error)) => {
            log::warn!("can't lock {}: {error}", path.display());
            Ok(Owned { path: None })
        },
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let Some(path) = &self.path else { return };
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((_, count)) = held.get_mut(path) else { return };
        *count -= 1;
        if *count == 0 {
            // Removed while still locked, then closed (which releases the
            // lock): a process that locks the file after that locks the one
            // on disk, never one that is gone.
            let _ = fs::remove_file(path);
            held.remove(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-owner-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// What another process does to hold a session: its own handle on the
    /// file, locked.
    fn another_process(agent_dir: &Path, session: &str) -> File {
        let path = lock_path(agent_dir, session);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(path).unwrap();
        file.try_lock().expect("nobody holds it yet");
        file
    }

    #[test]
    fn a_session_is_one_processs_at_a_time_and_free_once_that_process_lets_go() {
        let dir = scratch();
        let other = another_process(&dir, "s1");
        assert_eq!(own(&dir, "s1").map(|_| ()), Err(Elsewhere), "held by a live process");
        // Other sessions are nobody's.
        let mine = own(&dir, "s2").expect("free");
        // The process that holds one opens it again as the same owner.
        let again = own(&dir, "s2").expect("this process's already");
        drop(mine);
        assert!(another_process_would_fail(&dir, "s2"), "still held through the second");
        drop(again);
        // Gone (it closed, or died: the system drops the lock with it).
        drop(other);
        let taken = own(&dir, "s1").expect("free again");
        drop(taken);
        assert!(!lock_path(&dir, "s1").exists(), "nothing is left behind");
        let _ = fs::remove_dir_all(dir);
    }

    fn another_process_would_fail(agent_dir: &Path, session: &str) -> bool {
        let file = OpenOptions::new().write(true).open(lock_path(agent_dir, session)).unwrap();
        matches!(file.try_lock(), Err(TryLockError::WouldBlock))
    }
}
