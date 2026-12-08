//! How a command's exit status reads in the result.

use std::process::ExitStatus;

use dove_agent_model::Exit;
use dove_os::process::Ended;

/// How the command ended, for the chat's detail of the call: its exit code,
/// or the signal that killed it; `None` when it gave neither.
pub(crate) fn exit(status: ExitStatus) -> Option<Exit> {
    match dove_os::process::ended(status) {
        Ended::Success => Some(Exit::Code(0)),
        Ended::Code(code) => Some(Exit::Code(code)),
        Ended::Crash { status, .. } => Some(Exit::Code(status as i32)),
        Ended::Signal { number, .. } => Some(Exit::Signal(number)),
        Ended::Unknown => None,
    }
}

/// The final line for an unsuccessful exit; `None` for success.
pub(crate) fn describe(status: ExitStatus) -> Option<String> {
    Some(match dove_os::process::ended(status) {
        Ended::Success => return None,
        Ended::Signal { number, .. } => describe_signal(number),
        Ended::Crash { status, name } => describe_crash(status, name),
        Ended::Code(code) => format!("Exit code {code}."),
        Ended::Unknown => "The command ended without an exit code.".to_owned(),
    })
}

/// `Exit code N.`, or on Windows, for a crash (an NTSTATUS in the error or
/// debugger range), the status in hex with its meaning when known.
#[cfg(test)]
pub(crate) fn describe_code(code: i32, windows: bool) -> String {
    match dove_os::process::crash(code).filter(|_| windows) {
        Some(Ended::Crash { status, name }) => describe_crash(status, name),
        _ => format!("Exit code {code}."),
    }
}

/// `Exit status 0xC0000005 (access violation).`
fn describe_crash(status: u32, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("Exit status 0x{status:08X} ({name})."),
        None => format!("Exit status 0x{status:08X}."),
    }
}

/// `Killed by SIGSEGV (signal 11).`
pub(crate) fn describe_signal(signal: i32) -> String {
    match dove_os::process::signal_name(signal) {
        Some(name) => format!("Killed by {name} (signal {signal})."),
        None => format!("Killed by signal {signal}."),
    }
}
