//! The pipe on a process's stdin says so itself: its state, from
//! `proc_pidfdinfo`, has `PIPE_WANTR` while a reader sleeps on it.

use std::{io::PipeWriter, os::fd::AsRawFd};

/// The kernel's handle of the pipe's reading end.
pub(super) type PipeId = u64;

/// `struct pipe_fdinfo` of `<sys/proc_info.h>`: a `proc_fileinfo`,
/// then a `pipe_info`.
#[repr(C)]
struct PipeFdInfo {
    open_flags: u32,
    status: u32,
    offset: libc::off_t,
    kind: i32,
    guard_flags: u32,
    stat: libc::vinfo_stat,
    handle: u64,
    peer_handle: u64,
    /// The pipe's state: the `PIPE_*` flags of `<sys/pipe.h>`.
    state: libc::c_int,
    reserved: libc::c_int,
}

const PROC_PIDFDPIPEINFO: libc::c_int = 6;
/// "Reader wants some characters": a read sleeps on the pipe.
const PIPE_WANTR: libc::c_int = 0x008;

/// The pipe open as `fd` in process `pid`; `None` when that is no
/// pipe, or the process can't be asked.
fn pipe_info(pid: libc::pid_t, fd: libc::c_int) -> Option<PipeFdInfo> {
    // SAFETY: plain data, filled in by `proc_pidfdinfo`.
    let mut info: PipeFdInfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(size_of::<PipeFdInfo>()).ok()?;
    // SAFETY: `info` holds `size` bytes.
    let filled = unsafe { libc::proc_pidfdinfo(pid, fd, PROC_PIDFDPIPEINFO, (&raw mut info).cast(), size) };
    (filled == size).then_some(info)
}

/// The reading end of the pipe `pipe` writes to: the peer of dove's
/// own end.
pub(super) fn id(pipe: &PipeWriter) -> Option<PipeId> {
    // SAFETY: `getpid` has no preconditions.
    let me = unsafe { libc::getpid() };
    pipe_info(me, pipe.as_raw_fd()).map(|info| info.peer_handle).filter(|&handle| handle != 0)
}

/// Whether one of `pids` has the pipe `reading_end` as its stdin with a
/// read sleeping on it.
pub(super) fn reads(pids: &[u32], &reading_end: &PipeId) -> bool {
    pids.iter().any(|&pid| {
        libc::pid_t::try_from(pid)
            .ok()
            .and_then(|pid| pipe_info(pid, libc::STDIN_FILENO))
            .is_some_and(|info| info.handle == reading_end && info.state & PIPE_WANTR != 0)
    })
}
