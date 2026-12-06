//! The input dove gives a program, and whether the program is blocked
//! reading it.
//!
//! How that is known, per platform. In every case "not seen" is all a
//! `false` means: a reader that polls its input instead of blocking on it
//! (Node, a shell's `read` under Git Bash) can't be told from a program
//! that isn't reading.
//! - **Windows:** a read waiting on a pipe is charged to the pipe's quota
//!   like data nobody has read yet. So what the pipe dove holds lacks in
//!   quota, beyond what dove wrote into it, is a reader waiting.
//! - **Linux:** `/proc/<pid>/task/<tid>/syscall` names the system call a
//!   thread is blocked in and its first argument: `read` or `readv` on a
//!   file descriptor that is the pipe dove holds.
//! - **macOS:** the pipe on a process's stdin says so itself: its state,
//!   from `proc_pidfdinfo`, has `PIPE_WANTR` while a reader sleeps on it.
//! - **Unix:** a process stopped by a signal, as one is that reads the
//!   terminal from the background (`SIGTTIN`), is waiting for it.

use std::io::{self, PipeReader, PipeWriter, Write};

use super::Seen;

/// The pipe dove holds to a program's stdin.
pub(crate) struct Stdin {
    pipe: PipeWriter,
    /// The pipe as the system names it for the processes reading it.
    #[cfg(unix)]
    id: Option<sys::PipeId>,
    /// At most this many of the bytes written are still unread.
    #[cfg(windows)]
    unread: std::sync::atomic::AtomicU64,
}

impl Stdin {
    /// A pipe: the end a program reads as its stdin, and dove's end.
    pub fn pipe() -> io::Result<(PipeReader, Self)> {
        let (reader, pipe) = io::pipe()?;
        Ok((
            reader,
            Self {
                #[cfg(unix)]
                id: sys::id(&pipe),
                #[cfg(windows)]
                unread: std::sync::atomic::AtomicU64::new(0),
                pipe,
            },
        ))
    }

    /// Write `bytes` to the program.
    pub fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        #[cfg(windows)]
        self.unread.fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
        let mut pipe = &self.pipe;
        pipe.write_all(bytes)?;
        pipe.flush()
    }
}

/// Whether a process `seen` is blocked reading its input: the pipe dove
/// holds to it, or a terminal it was stopped for.
pub(super) fn reading(seen: &Seen<'_>) -> bool {
    seen.stopped || seen.stdin.is_some_and(|stdin| sys::reads(seen.pids, stdin))
}

#[cfg(windows)]
mod sys {
    use std::{ffi::c_void, os::windows::io::AsRawHandle, sync::atomic::Ordering};

    use super::Stdin;

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryInformationFile(file: *mut c_void, status: *mut IoStatus, info: *mut c_void, length: u32, class: u32) -> i32;
    }

    /// `IO_STATUS_BLOCK`.
    #[repr(C)]
    #[derive(Default)]
    struct IoStatus {
        status: usize,
        information: usize,
    }

    /// `FILE_PIPE_LOCAL_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct PipeLocal {
        kind: u32,
        configuration: u32,
        maximum_instances: u32,
        current_instances: u32,
        inbound_quota: u32,
        read_data_available: u32,
        outbound_quota: u32,
        write_quota_available: u32,
        state: u32,
        end: u32,
    }

    /// `FilePipeLocalInformation`.
    const PIPE_LOCAL: u32 = 24;

    /// Whether a read waits on the other end of `stdin`'s pipe. (The
    /// processes are not looked at: whoever reads this pipe reads the
    /// stdin dove gave the tree.)
    pub(super) fn reads(_pids: &[u32], stdin: &Stdin) -> bool {
        let mut pipe = PipeLocal::default();
        let mut status = IoStatus::default();
        // SAFETY: `pipe` is a writable buffer of the size passed, and the
        // handle is open while `stdin` is borrowed. The query doesn't wait
        // on the reader: its end is another file object.
        let queried = unsafe {
            NtQueryInformationFile(
                stdin.pipe.as_raw_handle(),
                &raw mut status,
                (&raw mut pipe).cast(),
                size_of::<PipeLocal>() as u32,
                PIPE_LOCAL,
            )
        };
        if queried < 0 {
            return false;
        }
        let taken = u64::from(pipe.outbound_quota.saturating_sub(pipe.write_quota_available));
        if taken == 0 {
            // Empty and nobody waiting: all that was written has been read.
            stdin.unread.store(0, Ordering::Relaxed);
            return false;
        }
        // Quota is taken by unread data or by a waiting read, never by
        // both at once: more than dove's unread bytes is a read.
        taken > stdin.unread.load(Ordering::Relaxed)
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::{fs, io::PipeWriter, os::fd::AsRawFd, path::PathBuf};

    use super::Stdin;

    /// What `/proc/<pid>/fd/<n>` links to for the pipe: `pipe:[4242]`.
    pub(super) type PipeId = PathBuf;

    pub(super) fn id(pipe: &PipeWriter) -> Option<PipeId> {
        fs::read_link(format!("/proc/self/fd/{}", pipe.as_raw_fd())).ok()
    }

    /// Whether a thread of one of `pids` is blocked in a read of `stdin`'s
    /// pipe.
    pub(super) fn reads(pids: &[u32], stdin: &Stdin) -> bool {
        let Some(pipe) = &stdin.id else { return false };
        pids.iter().any(|pid| {
            let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else { return false };
            threads.flatten().any(|thread| {
                let Ok(call) = fs::read_to_string(thread.path().join("syscall")) else { return false };
                blocked_read(&call).is_some_and(|fd| fs::read_link(format!("/proc/{pid}/fd/{fd}")).is_ok_and(|read| read == *pipe))
            })
        })
    }

    /// The file descriptor a thread is blocked reading, from its `syscall`
    /// file: the call's number, then its arguments in hex (`0 0x0
    /// 0x7ffc… 0x2000 …` is `read(0, …)` on x86-64).
    pub(super) fn blocked_read(call: &str) -> Option<u64> {
        let mut fields = call.split_whitespace();
        let number = fields.next()?.parse::<libc::c_long>().ok()?;
        if number != libc::SYS_read && number != libc::SYS_readv {
            return None;
        }
        u64::from_str_radix(fields.next()?.strip_prefix("0x")?, 16).ok()
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::{io::PipeWriter, os::fd::AsRawFd};

    use super::Stdin;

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

    /// Whether one of `pids` has `stdin`'s pipe as its stdin with a read
    /// sleeping on it.
    pub(super) fn reads(pids: &[u32], stdin: &Stdin) -> bool {
        let Some(reading_end) = stdin.id else { return false };
        pids.iter().any(|&pid| {
            libc::pid_t::try_from(pid)
                .ok()
                .and_then(|pid| pipe_info(pid, libc::STDIN_FILENO))
                .is_some_and(|info| info.handle == reading_end && info.state & PIPE_WANTR != 0)
        })
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
mod sys {
    use std::io::PipeWriter;

    use super::Stdin;

    pub(super) type PipeId = ();

    pub(super) fn id(_pipe: &PipeWriter) -> Option<PipeId> {
        None
    }

    /// Not known here: such a pipe has no id.
    pub(super) fn reads(_pids: &[u32], stdin: &Stdin) -> bool {
        stdin.id.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_syscall_line_names_the_descriptor_a_thread_is_blocked_reading() {
        let read = format!("{} 0x0 0x7ffc8a2b1c40 0x2000 0x0 0x0 0x0 0x7ffc8a2b1b98 0x7f1c2a914a5d", libc::SYS_read);
        assert_eq!(sys::blocked_read(&read), Some(0));
        let readv = format!("{} 0x1f 0x7ffc8a2b1c40 0x2 0x0 0x0 0x0 0x7ffc8a2b1b98 0x7f1c2a914a5d", libc::SYS_readv);
        assert_eq!(sys::blocked_read(&readv), Some(31));
        let write = format!("{} 0x0 0x7ffc8a2b1c40 0x2000 0x0 0x0 0x0 0x7ffc 0x7f1c", libc::SYS_write);
        assert_eq!(sys::blocked_read(&write), None);
        assert_eq!(sys::blocked_read("running"), None);
        assert_eq!(sys::blocked_read("-1 0x7ffc8a2b1b98 0x7f1c2a914a5d"), None);
    }

    /// This test binary as a child: `DOVE_STDIN_CHILD=read` reads a line
    /// of its stdin, `=sleep` leaves it alone for a while.
    #[test]
    fn a_process_blocked_reading_the_pipe_is_seen_and_one_that_is_not_reading_is_not() {
        if let Ok(what) = std::env::var("DOVE_STDIN_CHILD") {
            if what == "read" {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
            } else {
                std::thread::sleep(Duration::from_secs(20));
            }
            std::process::exit(0);
        }
        let child = |what: &str| {
            let (reader, stdin) = Stdin::pipe().unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "tools::waiting::input::tests::a_process_blocked_reading_the_pipe_is_seen_and_one_that_is_not_reading_is_not",
                    "--exact",
                    "--nocapture",
                ])
                .env("DOVE_STDIN_CHILD", what)
                .stdin(reader)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = command.spawn().unwrap();
            // The command's copy of the reading end goes with it.
            drop(command);
            (child, stdin)
        };
        let sees = |pid: u32, stdin: &Stdin| sys::reads(&[pid], stdin);

        let (mut reader, stdin) = child("read");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !sees(reader.id(), &stdin) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(sees(reader.id(), &stdin), "the child blocked in a read of its stdin was not seen");

        // A second pipe, to a child that never reads it: nothing is seen
        // on it, before or after dove writes into it.
        let (mut sleeper, unread) = child("sleep");
        std::thread::sleep(Duration::from_millis(500));
        assert!(!sees(sleeper.id(), &unread), "a child that doesn't read its stdin was seen reading");
        unread.write_all(b"y\n").unwrap();
        assert!(!sees(sleeper.id(), &unread), "bytes nobody read were taken for a waiting read");
        let _ = sleeper.kill();
        let _ = sleeper.wait();

        // The answer ends the read, and the child.
        stdin.write_all(b"y\n").unwrap();
        assert!(reader.wait().unwrap().success());
        assert!(!sees(reader.id(), &stdin), "a process that is gone was seen reading");
    }
}
