//! Writing a call's changes all or nothing. Phase 1 writes each new
//! content to a temporary file beside its target and checks that no target
//! changed since it was read; phase 2 renames the temporaries over the
//! targets in order (deletes and moves in the same order), and on a failure
//! puts every file already changed back as it was.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError, Weak},
};

use crate::tools::util;

/// Process-wide per-canonical-path mutex table, used to serialize concurrent
/// `edit` commits and `write` replacements across non-isolated agents so their
/// verify-then-replace sequences cannot race in the TOCTOU window.
static PATH_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

fn lock_key(path: &Path) -> PathBuf {
    dove_os::paths::path_key(&util::canonical_key(path))
}

/// Run `f` while holding the per-canonical-path locks for every path in
/// `paths`, acquired in sorted deterministic order (deduplicated) to prevent
/// AB/BA deadlocks and self-deadlocks on case-only renames.
pub(crate) fn with_path_locks<R>(paths: impl IntoIterator<Item = impl AsRef<Path>>, f: impl FnOnce() -> R) -> R {
    let mut keys: Vec<PathBuf> = paths.into_iter().map(|path| lock_key(path.as_ref())).collect();
    keys.sort();
    keys.dedup();
    let arcs: Vec<Arc<Mutex<()>>> = {
        let mut map = PATH_LOCKS.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() > 256 {
            map.retain(|_, lock| lock.strong_count() > 0);
        }
        keys.into_iter()
            .map(|key| {
                if let Some(arc) = map.get(&key).and_then(Weak::upgrade) {
                    arc
                } else {
                    let arc = Arc::new(Mutex::new(()));
                    map.insert(key, Arc::downgrade(&arc));
                    arc
                }
            })
            .collect()
    };
    let _guards: Vec<_> = arcs.iter().map(|lock| lock.lock().unwrap_or_else(PoisonError::into_inner)).collect();
    f()
}

/// One file's change, as bytes.
pub(super) struct Change {
    pub target: PathBuf,
    pub display: String,
    /// The bytes read when the edit was staged; `None`: the file did not exist.
    pub before: Option<Vec<u8>>,
    pub after: After,
}

pub(super) enum After {
    Write(Vec<u8>),
    Delete,
    /// Write `content` at `dest`, then remove the target.
    Move {
        dest: PathBuf,
        display: String,
        content: Vec<u8>,
    },
}

/// Targets whose phase-2 step fails, for tests of the rollback.
#[cfg(test)]
pub(super) static FAIL_AT: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn injected(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_AT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|failing| util::canonical_key(failing) == util::canonical_key(path))
    {
        return Err(io::Error::other("injected failure"));
    }
    let _ = path;
    Ok(())
}

/// How to put a file back.
enum Undo {
    /// Write these bytes back.
    Restore(PathBuf, Vec<u8>),
    /// Remove a file the call created.
    Remove(PathBuf),
}

impl Undo {
    fn run(&self) -> io::Result<()> {
        match self {
            Self::Restore(path, bytes) => util::replace_file(path, bytes),
            Self::Remove(path) => match std::fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
        }
    }
}

/// Commit `changes`; on failure nothing is left changed (or the message
/// names what could not be restored).
pub(super) fn commit(changes: &[Change]) -> Result<(), String> {
    // Phase 1: temporaries, then the targets re-checked.
    let mut temps: Vec<Option<PathBuf>> = Vec::with_capacity(changes.len());
    let cleanup = |temps: &[Option<PathBuf>]| {
        for temp in temps.iter().flatten() {
            let _ = std::fs::remove_file(temp);
        }
    };
    for change in changes {
        let (beside, content) = match &change.after {
            After::Write(content) => (&change.target, content),
            After::Move { dest, content, .. } => (dest, content),
            After::Delete => {
                temps.push(None);
                continue;
            }
        };
        let written = util::temp_beside(beside).and_then(|temp| std::fs::write(&temp, content).map(|()| temp));
        match written {
            Ok(temp) => temps.push(Some(temp)),
            Err(error) => {
                cleanup(&temps);
                return Err(format!(
                    "Nothing was written: preparing {} failed ({}).",
                    change.display,
                    util::io_message(&error, &change.display)
                ));
            }
        }
    }
    let lock_targets: Vec<&Path> = changes
        .iter()
        .flat_map(|change| {
            let dest = match &change.after {
                After::Move { dest, .. } => Some(dest.as_path()),
                _ => None,
            };
            std::iter::once(change.target.as_path()).chain(dest)
        })
        .collect();

    with_path_locks(lock_targets, || {
        for change in changes {
            let now = match util::read_bytes(&change.target) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => {
                    cleanup(&temps);
                    return Err(format!("Nothing was written: {}", util::io_message(&error, &change.display)));
                }
            };
            if now.as_deref() != change.before.as_deref() {
                cleanup(&temps);
                return Err(format!(
                    "Nothing was written: {} changed while this edit was being prepared (another program or agent wrote it). Read it again and redo the edit.",
                    change.display
                ));
            }
            if let After::Move { dest, display, .. } = &change.after {
                let same_file = lock_key(dest) == lock_key(&change.target);
                if !same_file && std::fs::symlink_metadata(dest).is_ok() {
                    cleanup(&temps);
                    return Err(format!(
                        "Nothing was written: {display} appeared while this edit was being prepared (another program or agent created it). Pick another name, or delete it first."
                    ));
                }
            }
        }

        // Phase 2: in order, each step undoable.
        let mut undo: Vec<Undo> = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            let step = (|| -> io::Result<Vec<Undo>> {
                match &change.after {
                    After::Write(_) => {
                        injected(&change.target)?;
                        util::rename_over(temps[index].as_ref().expect("a temporary"), &change.target)?;
                        Ok(vec![match &change.before {
                            Some(bytes) => Undo::Restore(change.target.clone(), bytes.clone()),
                            None => Undo::Remove(change.target.clone()),
                        }])
                    }
                    After::Delete => {
                        injected(&change.target)?;
                        util::recycle(&change.target)?;
                        Ok(vec![Undo::Restore(change.target.clone(), change.before.clone().unwrap_or_default())])
                    }
                    After::Move { dest, .. } => {
                        injected(dest)?;
                        let previous = util::read_bytes(dest).ok();
                        util::rename_over(temps[index].as_ref().expect("a temporary"), dest)?;
                        let dest_undo = match previous {
                            Some(bytes) => Undo::Restore(dest.clone(), bytes),
                            None => Undo::Remove(dest.clone()),
                        };
                        let same_file = lock_key(dest) == lock_key(&change.target);
                        if !same_file && let Err(error) = std::fs::remove_file(&change.target) {
                            let _ = dest_undo.run();
                            return Err(error);
                        }
                        Ok(vec![dest_undo, Undo::Restore(change.target.clone(), change.before.clone().unwrap_or_default())])
                    }
                }
            })();
            match step {
                Ok(steps) => undo.extend(steps),
                Err(error) => {
                    cleanup(&temps[index..]);
                    let failed: Vec<String> = undo.iter().rev().filter_map(|step| step.run().err().map(|e| e.to_string())).collect();
                    let what = match &change.after {
                        After::Move { display, .. } => format!("moving {} to {display}", change.display),
                        After::Delete => format!("deleting {}", change.display),
                        After::Write(_) => format!("writing {}", change.display),
                    };
                    let restored = if index == 0 {
                        "nothing else had been changed".to_owned()
                    } else if failed.is_empty() {
                        "the files already changed were put back as they were".to_owned()
                    } else {
                        format!("restoring the files already changed failed too ({}); check them", failed.join("; "))
                    };
                    return Err(format!("The edit was not applied: {what} failed ({error}); {restored}."));
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::sync::{Arc, Barrier};

    use super::*;
    use crate::tools::testing::Harness;

    #[test]
    fn concurrent_commits_on_same_file_do_not_silently_clobber_each_other() {
        let h = Harness::new();
        for round in 0..16 {
            let initial = format!("round-{round}-initial\n").into_bytes();
            let path = h.path("shared.txt");
            std::fs::write(&path, &initial).unwrap();

            const WORKERS: usize = 6;
            let barrier = Arc::new(Barrier::new(WORKERS));
            let results: Vec<(usize, Result<(), String>)> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..WORKERS)
                    .map(|id| {
                        let barrier = barrier.clone();
                        let path = path.clone();
                        let before = initial.clone();
                        scope.spawn(move || {
                            let change = Change {
                                target: path,
                                display: "shared.txt".into(),
                                before: Some(before),
                                after: After::Write(format!("round-{round}-worker-{id}\n").into_bytes()),
                            };
                            barrier.wait();
                            (id, commit(&[change]))
                        })
                    })
                    .collect();
                handles.into_iter().map(|handle| handle.join().unwrap()).collect()
            });

            let winners: Vec<usize> = results.iter().filter_map(|(id, res)| res.is_ok().then_some(*id)).collect();
            let losers: Vec<&str> = results.iter().filter_map(|(_, res)| res.as_ref().err().map(String::as_str)).collect();
            assert_eq!(winners.len(), 1, "round {round}: expected exactly 1 winning commit, got {winners:?}");
            assert_eq!(losers.len(), WORKERS - 1);
            for err in losers {
                assert!(err.contains("changed while this edit was being prepared"), "{err}");
            }
            assert_eq!(h.read_file("shared.txt"), format!("round-{round}-worker-{}\n", winners[0]));
        }
    }

    #[test]
    fn concurrent_multifile_commits_in_opposite_order_do_not_deadlock() {
        let h = Harness::new();
        for round in 0..12 {
            let a_init = format!("a-{round}\n").into_bytes();
            let b_init = format!("b-{round}\n").into_bytes();
            let a = h.path("a.txt");
            let b = h.path("b.txt");
            std::fs::write(&a, &a_init).unwrap();
            std::fs::write(&b, &b_init).unwrap();

            let barrier = Arc::new(Barrier::new(2));
            let (res_ab, res_ba) = std::thread::scope(|scope| {
                let b1 = barrier.clone();
                let (a1, b1_path, a1_init, b1_init) = (a.clone(), b.clone(), a_init.clone(), b_init.clone());
                let t1 = scope.spawn(move || {
                    let changes = vec![
                        Change { target: a1, display: "a.txt".into(), before: Some(a1_init), after: After::Write(b"from-ab\n".to_vec()) },
                        Change {
                            target: b1_path,
                            display: "b.txt".into(),
                            before: Some(b1_init),
                            after: After::Write(b"from-ab\n".to_vec()),
                        },
                    ];
                    b1.wait();
                    commit(&changes)
                });
                let b2 = barrier.clone();
                let t2 = scope.spawn(move || {
                    let changes = vec![
                        Change { target: b, display: "b.txt".into(), before: Some(b_init), after: After::Write(b"from-ba\n".to_vec()) },
                        Change { target: a, display: "a.txt".into(), before: Some(a_init), after: After::Write(b"from-ba\n".to_vec()) },
                    ];
                    b2.wait();
                    commit(&changes)
                });
                (t1.join().unwrap(), t2.join().unwrap())
            });

            assert_ne!(res_ab.is_ok(), res_ba.is_ok(), "round {round}: exactly one multi-file commit must succeed");
            let expected = if res_ab.is_ok() { "from-ab\n" } else { "from-ba\n" };
            assert_eq!(h.read_file("a.txt"), expected);
            assert_eq!(h.read_file("b.txt"), expected);
        }
    }
}
