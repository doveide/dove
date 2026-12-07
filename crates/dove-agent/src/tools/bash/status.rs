//! How a command's exit status reads in the result.

use std::process::ExitStatus;

use dove_agent_model::Exit;

/// How the command ended, for the chat's detail of the call: its exit code,
/// or the signal that killed it; `None` when it gave neither.
pub(crate) fn exit(status: ExitStatus) -> Option<Exit> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return Some(Exit::Signal(signal));
        }
    }
    status.code().map(Exit::Code)
}

/// The final line for an unsuccessful exit; `None` for success.
pub(crate) fn describe(status: ExitStatus) -> Option<String> {
    if status.success() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return Some(describe_signal(signal));
        }
    }
    Some(match status.code() {
        Some(code) => describe_code(code, cfg!(windows)),
        None => "The command ended without an exit code.".to_owned(),
    })
}

/// `Exit code N.`, or on Windows, for a crash (an NTSTATUS in the error or
/// debugger range), the status in hex with its meaning when known.
pub(crate) fn describe_code(code: i32, windows: bool) -> String {
    let status = code as u32;
    if windows && (status & 0xC000_0000 == 0xC000_0000 || matches!(status, 0x8000_0003 | 0x8000_0004)) {
        return match ntstatus_name(status) {
            Some(name) => format!("Exit status 0x{status:08X} ({name})."),
            None => format!("Exit status 0x{status:08X}."),
        };
    }
    format!("Exit code {code}.")
}

fn ntstatus_name(status: u32) -> Option<&'static str> {
    Some(match status {
        0x8000_0003 => "breakpoint",
        0x8000_0004 => "single step",
        0xC000_0005 => "access violation",
        0xC000_0017 => "out of memory",
        0xC000_001D => "illegal instruction",
        0xC000_008C => "array bounds exceeded",
        0xC000_008E => "floating-point division by zero",
        0xC000_0094 => "integer division by zero",
        0xC000_0095 => "integer overflow",
        0xC000_00FD => "stack overflow",
        0xC000_013A => "interrupted by Ctrl+C",
        0xC000_0135 => "a required DLL was not found",
        0xC000_0139 => "a DLL entry point was not found",
        0xC000_0142 => "a DLL failed to initialize",
        0xC000_0409 => "stack buffer overrun or fail-fast exit",
        0xC000_0374 => "heap corruption",
        _ => return None,
    })
}

/// `Killed by SIGSEGV (signal 11).`
#[cfg(unix)]
pub(crate) fn describe_signal(signal: i32) -> String {
    match signal_name(signal) {
        Some(name) => format!("Killed by {name} (signal {signal})."),
        None => format!("Killed by signal {signal}."),
    }
}

#[cfg(unix)]
fn signal_name(signal: i32) -> Option<&'static str> {
    Some(match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGSYS => "SIGSYS",
        _ => return None,
    })
}
