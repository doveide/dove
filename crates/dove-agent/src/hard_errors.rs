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
//! behaviour.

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
    use std::process::Command;

    use windows_sys::Win32::System::Diagnostics::Debug::{
        GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };

    const CHILD: &str = "DOVE_HARD_ERRORS_CHILD";

    /// A program dove starts must get the mode too: it is the child that
    /// fails to load, and the child's mode that decides whether a box shows.
    /// The test runs itself as that child and reads the mode it was given.
    #[test]
    fn a_program_dove_starts_shows_no_system_error_box() {
        if std::env::var_os(CHILD).is_some() {
            // SAFETY: reads this process's error mode.
            println!("mode={}", unsafe { GetErrorMode() });
            return;
        }
        // Whatever started the tests may have set the mode already.
        // SAFETY: writes this process's error mode.
        unsafe { SetErrorMode(0) };
        super::silence();

        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "hard_errors::tests::a_program_dove_starts_shows_no_system_error_box", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let mode: u32 = text
            .lines()
            .find_map(|line| line.strip_prefix("mode="))
            .unwrap_or_else(|| panic!("the child printed no mode: {text}"))
            .parse()
            .unwrap();
        let quiet = SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX;
        assert_eq!(mode & quiet, quiet, "the child's error mode is {mode:#x}");
    }
}
