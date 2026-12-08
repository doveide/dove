//! `/proc/<pid>/task/<tid>/syscall` names the system call a thread is
//! blocked in and its first argument: `read` or `readv` on a file
//! descriptor that is the pipe dove holds.

use std::{fs, io::PipeWriter, os::fd::AsRawFd, path::PathBuf};

/// What `/proc/<pid>/fd/<n>` links to for the pipe: `pipe:[4242]`.
pub(super) type PipeId = PathBuf;

pub(super) fn id(pipe: &PipeWriter) -> Option<PipeId> {
    fs::read_link(format!("/proc/self/fd/{}", pipe.as_raw_fd())).ok()
}

/// Whether a thread of one of `pids` is blocked in a read of `pipe`.
pub(super) fn reads(pids: &[u32], pipe: &PipeId) -> bool {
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
fn blocked_read(call: &str) -> Option<u64> {
    let mut fields = call.split_whitespace();
    let number = fields.next()?.parse::<libc::c_long>().ok()?;
    if number != libc::SYS_read && number != libc::SYS_readv {
        return None;
    }
    u64::from_str_radix(fields.next()?.strip_prefix("0x")?, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_syscall_line_names_the_descriptor_a_thread_is_blocked_reading() {
        let read = format!("{} 0x0 0x7ffc8a2b1c40 0x2000 0x0 0x0 0x0 0x7ffc8a2b1b98 0x7f1c2a914a5d", libc::SYS_read);
        assert_eq!(blocked_read(&read), Some(0));
        let readv = format!("{} 0x1f 0x7ffc8a2b1c40 0x2 0x0 0x0 0x0 0x7ffc8a2b1b98 0x7f1c2a914a5d", libc::SYS_readv);
        assert_eq!(blocked_read(&readv), Some(31));
        let write = format!("{} 0x0 0x7ffc8a2b1c40 0x2000 0x0 0x0 0x0 0x7ffc 0x7f1c", libc::SYS_write);
        assert_eq!(blocked_read(&write), None);
        assert_eq!(blocked_read("running"), None);
        assert_eq!(blocked_read("-1 0x7ffc8a2b1b98 0x7f1c2a914a5d"), None);
    }
}
