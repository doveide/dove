//! Windows' "System Error" boxes, kept off the screen for everything dove
//! starts.
//!
//! When a program cannot start (a DLL it imports is missing, say) Windows
//! shows a dialog in that program's name and keeps the process alive behind
//! it until someone clicks OK. dove starts programs nobody is watching:
//! toolchain detection runs every compiler and debugger it finds with
//! `--version` (an LLVM folder that has `lldb-dap.exe` without `liblldb.dll`
//! put that box up on every start), and language servers, debug adapters and
//! an agent's own commands are the same. With the error mode set, such a
//! program exits at once with the loader's status (`0xC0000135`) and dove
//! reports it as it reports any tool that doesn't run.
//!
//! The mode belongs to the process and children inherit it, so setting it once
//! at startup covers every spawn. The terminal daemon is the exception: it is
//! started with `CREATE_DEFAULT_ERROR_MODE` (dove-remote) and never calls
//! [`silence`], so what the user runs in a terminal keeps Windows' own
//! behaviour. A terminal that runs without the daemon (the PTY of the view's
//! own, when the daemon can't start) is a child of dove like any other, and
//! quiet.

/// Turn the dialogs off for this process and the programs it starts. Call it
/// in `main` before anything is started. Does nothing on other systems, which
/// have no such dialog.
pub fn silence() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode,
        };
        // Crash dialogs (SEM_NOGPFAULTERRORBOX) are left alone: a crash still
        // reaches Windows Error Reporting and a just-in-time debugger.
        // SAFETY: both calls only read and write the process's error mode.
        unsafe { SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX) };
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::{
        os::windows::process::CommandExt as _,
        process::{Command, Output},
    };

    use windows_sys::Win32::System::{
        Diagnostics::Debug::{GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX},
        Threading::CREATE_DEFAULT_ERROR_MODE,
    };

    /// Which process of the test this one is.
    const ROLE: &str = "DOVE_HARD_ERRORS_ROLE";

    /// This test again, as `role`.
    fn again(role: &str, flags: u32) -> Output {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "hard_errors::tests::a_program_dove_starts_shows_no_system_error_box", "--nocapture"])
            .env(ROLE, role)
            .creation_flags(flags)
            .output()
            .unwrap()
    }

    /// It is the program that fails to load whose mode decides whether a
    /// box shows. The test runs itself as dove started the way Explorer
    /// starts it (Windows' default mode, whatever mode the tests run in),
    /// which starts itself once more as the program and passes on the mode
    /// that one was given.
    #[test]
    fn a_program_dove_starts_shows_no_system_error_box() {
        match std::env::var(ROLE).as_deref() {
            Ok("program") => {
                // SAFETY: reads this process's error mode.
                println!("mode={}", unsafe { GetErrorMode() });
                return;
            }
            Ok("dove") => {
                super::silence();
                print!("{}", String::from_utf8_lossy(&again("program", 0).stdout));
                return;
            }
            _ => {}
        }
        let output = again("dove", CREATE_DEFAULT_ERROR_MODE);
        let text = String::from_utf8_lossy(&output.stdout);
        // With one test thread the line starts with the test's name.
        let mode: u32 = text
            .lines()
            .find_map(|line| line.split_once("mode="))
            .unwrap_or_else(|| panic!("the program printed no mode: {text}"))
            .1
            .trim()
            .parse()
            .unwrap();
        let quiet = SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX;
        assert_eq!(mode & quiet, quiet, "the program's error mode is {mode:#x}");
    }
}
