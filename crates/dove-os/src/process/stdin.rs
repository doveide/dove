//! The input dove gives a program, and whether the program is blocked
//! reading it.
//!
//! In every case "not seen" is all a `false` means: a reader that polls its
//! input instead of blocking on it (Node, a shell's `read` under Git Bash)
//! can't be told from a program that isn't reading.
//! - **Windows:** the quota the pipe has taken (see `stdin/windows.rs`).
//! - **Linux:** the system call each thread is blocked in, from `/proc`.
//! - **macOS:** the pipe's own state, from `proc_pidfdinfo`.

use std::io::{self, PipeReader};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
use windows as imp;

/// The pipe dove holds to a program's stdin.
pub struct Stdin(imp::Stdin);

impl Stdin {
    /// A pipe: the end a program reads as its stdin, and dove's end.
    pub fn pipe() -> io::Result<(PipeReader, Self)> {
        let (reader, pipe) = io::pipe()?;
        Ok((reader, Self(imp::Stdin::new(pipe))))
    }

    /// Write `bytes` to the program.
    pub fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all(bytes)
    }

    /// Whether one of `pids` (the processes the program runs as) is blocked
    /// reading this pipe. Not seen while dove is writing to it.
    pub fn read_waits(&self, pids: &[u32]) -> bool {
        self.0.reads(pids)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    use super::*;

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
                    "process::stdin::tests::a_process_blocked_reading_the_pipe_is_seen_and_one_that_is_not_reading_is_not",
                    "--exact",
                    "--nocapture",
                ])
                .env("DOVE_STDIN_CHILD", what)
                .stdin(reader)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = crate::spawn::quiet(&mut command).spawn().unwrap();
            // The command's copy of the reading end goes with it.
            drop(command);
            (child, stdin)
        };
        let sees = |pid: u32, stdin: &Stdin| stdin.read_waits(&[pid]);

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
