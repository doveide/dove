use std::io::{self, PipeWriter, Write as _};

#[cfg(target_os = "linux")]
use super::linux as os;
#[cfg(target_os = "macos")]
use super::macos as os;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use other as os;

pub(super) struct Stdin {
    pipe: PipeWriter,
    /// The pipe as the system names it for the processes reading it.
    id: Option<os::PipeId>,
}

impl Stdin {
    pub(super) fn new(pipe: PipeWriter) -> Self {
        Self { id: os::id(&pipe), pipe }
    }

    pub(super) fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        let mut pipe = &self.pipe;
        pipe.write_all(bytes)?;
        pipe.flush()
    }

    pub(super) fn reads(&self, pids: &[u32]) -> bool {
        self.id.as_ref().is_some_and(|id| os::reads(pids, id))
    }
}

/// Elsewhere a pipe has no name to look for.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod other {
    use std::io::PipeWriter;

    pub(super) type PipeId = ();

    pub(super) fn id(_pipe: &PipeWriter) -> Option<PipeId> {
        None
    }

    pub(super) fn reads(_pids: &[u32], _pipe: &PipeId) -> bool {
        false
    }
}
