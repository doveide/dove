//! What recording needs from the operating system: whether dove runs
//! elevated, Ctrl+C to a recorder, whether a process still runs, and the
//! processes one can attach to.

use std::process::{Command, Stdio};

/// Whether dove runs with administrator rights (Windows), or as root.
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, HANDLE},
            Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };
        // SAFETY: plain Win32 calls on a token this function opens and closes.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut size = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            );
            CloseHandle(token);
            ok != 0 && elevation.TokenIsElevated != 0
        }
    }
    #[cfg(unix)]
    {
        Command::new("id")
            .arg("-u")
            .output()
            .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).trim() == "0")
    }
}

/// Whether process `pid` is still running.
pub fn is_running(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, WAIT_TIMEOUT},
            System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        };
        // SAFETY: a handle this function opens, waits on without blocking
        // and closes.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
            CloseHandle(handle);
            running
        }
    }
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

/// Ask process `pid` to stop as Ctrl+C would (samply, py-spy and
/// dotnet-trace then write what they recorded). Whether it was sent.
pub fn interrupt(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
        };
        // The recorder runs in a console of its own (without a window):
        // join it, send Ctrl+C to everything in it but dove, and leave.
        // SAFETY: console calls; dove ignores Ctrl+C while attached.
        unsafe {
            if AttachConsole(pid) == 0 {
                // Already in a console (dove started from a terminal).
                FreeConsole();
                if AttachConsole(pid) == 0 {
                    return false;
                }
            }
            SetConsoleCtrlHandler(None, 1);
            let sent = GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) != 0;
            FreeConsole();
            // The event is delivered on another thread: keep ignoring it
            // until it has been.
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(500));
                SetConsoleCtrlHandler(None, 0);
            });
            sent
        }
    }
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-INT", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

/// A running process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    /// Resident memory in KiB, when known.
    pub memory_kb: Option<u64>,
}

/// The processes one could attach to, largest first.
pub fn processes() -> Vec<Process> {
    let mut list = if cfg!(windows) {
        let mut command = Command::new("tasklist");
        command.args(["/FO", "CSV", "/NH"]);
        output(command).map(|text| parse_tasklist(&text)).unwrap_or_default()
    } else {
        let mut command = Command::new("ps");
        command.args(["-axo", "pid=,rss=,comm="]);
        output(command).map(|text| parse_ps(&text)).unwrap_or_default()
    };
    let me = std::process::id();
    list.retain(|process| process.pid != 0 && process.pid != me);
    list.sort_by(|a, b| b.memory_kb.cmp(&a.memory_kb).then_with(|| a.name.cmp(&b.name)));
    list
}

fn output(mut command: Command) -> Option<String> {
    command.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(crate::CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `tasklist /FO CSV /NH`: `"name","pid","session","#","12,345 K"`.
fn parse_tasklist(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split("\",\"").map(|field| field.trim_matches('"')).collect();
            let pid = fields.get(1)?.parse().ok()?;
            let memory_kb = fields.get(4).and_then(|memory| {
                let digits: String = memory.chars().filter(char::is_ascii_digit).collect();
                digits.parse().ok()
            });
            Some(Process {
                pid,
                name: fields[0].to_owned(),
                memory_kb,
            })
        })
        .collect()
}

/// `ps -axo pid=,rss=,comm=`: `  123  4567 /usr/bin/thing`.
fn parse_ps(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let memory_kb = parts.next()?.parse().ok();
            let command = parts.collect::<Vec<_>>().join(" ");
            let name = command.rsplit('/').next().unwrap_or(&command).to_owned();
            (!name.is_empty()).then_some(Process { pid, name, memory_kb })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tasklist() {
        let text = "\"System Idle Process\",\"0\",\"Services\",\"0\",\"8 K\"\r\n\
                    \"api.exe\",\"4312\",\"Console\",\"1\",\"123,456 K\"\r\n";
        assert_eq!(parse_tasklist(text), [
            Process {
                pid: 0,
                name: "System Idle Process".into(),
                memory_kb: Some(8)
            },
            Process {
                pid: 4312,
                name: "api.exe".into(),
                memory_kb: Some(123_456)
            },
        ]);
    }

    #[test]
    fn reads_ps() {
        let text = "    1  1024 /sbin/launchd\n  812 52000 /Applications/Thing.app/Contents/MacOS/Thing Helper\n";
        let list = parse_ps(text);
        assert_eq!(list[0].name, "launchd");
        assert_eq!(list[1].pid, 812);
        assert_eq!(list[1].name, "Thing Helper");
        assert_eq!(list[1].memory_kb, Some(52000));
    }
}
