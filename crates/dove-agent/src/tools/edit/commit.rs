//! Writing a call's changes all or nothing. Phase 1 writes each new
//! content to a temporary file beside its target and checks that no target
//! changed since it was read; phase 2 renames the temporaries over the
//! targets in order (deletes and moves in the same order), and on a failure
//! puts every file already changed back as it was.

use std::{
    io,
    path::{Path, PathBuf},
};

use crate::tools::util;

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
                    let same_file = util::canonical_key(dest) == util::canonical_key(&change.target);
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
}
