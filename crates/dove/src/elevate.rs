//! dove runs as administrator on Windows, so the profiler's recorder (ETW,
//! through samply/xperf) works without asking each time.
//!
//! A launch without admin rights relaunches itself through UAC ("runas")
//! with the same folder and flags, and exits. It is done at startup rather
//! than with a `requireAdministrator` manifest: GPUI embeds its own manifest,
//! and a manifest would also make every test binary demand elevation.
//!
//! The persistence daemon (`dove --daemon`) is started by the elevated app,
//! so it inherits the rights. The automation harness (`DOVE_AUTOMATION=1`)
//! stays unelevated: its pipe client runs as a normal process, and an
//! elevated dove driven from an unelevated pipe would be a way around UAC.

use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

use crate::projects::instance::Args;

/// Make sure this process runs as administrator: relaunch elevated and
/// exit when it doesn't. Returns when it does (or elevation doesn't apply).
pub fn ensure(args: &Args, cwd: &Path, automation: bool) {
    if !cfg!(windows) || automation {
        return;
    }
    #[cfg(windows)]
    win::ensure(&relaunch_args(args, cwd));
}

/// The arguments for the elevated relaunch: the same flags and (resolved)
/// folder, plus where the launch came from.
pub fn relaunch_args(args: &Args, cwd: &Path) -> Vec<OsString> {
    let mut out = Vec::new();
    if args.new_instance {
        out.push(OsString::from("--new-instance"));
    }
    let mut cwd_flag = OsString::from("--cwd=");
    cwd_flag.push(args.cwd.as_deref().unwrap_or(cwd));
    out.push(cwd_flag);
    if let Some(folder) = &args.folder {
        out.push(folder.as_os_str().to_owned());
    }
    out
}

/// One command line from `args`, quoted the way the C runtime (and Rust's
/// `std::env::args`) splits it back.
pub fn command_line(args: &[OsString]) -> Vec<u16> {
    let mut line: Vec<u16> = Vec::new();
    for (ix, arg) in args.iter().enumerate() {
        if ix > 0 {
            line.push(u16::from(b' '));
        }
        quote_into(&mut line, arg);
    }
    line
}

fn quote_into(line: &mut Vec<u16>, arg: &OsStr) {
    #[cfg(windows)]
    let units: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(arg).collect();
    #[cfg(not(windows))]
    let units: Vec<u16> = arg.to_string_lossy().encode_utf16().collect();
    let space = u16::from(b' ');
    let tab = u16::from(b'\t');
    let quote = u16::from(b'"');
    let backslash = u16::from(b'\\');
    if !units.is_empty() && !units.iter().any(|&unit| unit == space || unit == tab || unit == quote) {
        line.extend_from_slice(&units);
        return;
    }
    line.push(quote);
    let mut backslashes = 0;
    for &unit in &units {
        if unit == backslash {
            backslashes += 1;
            continue;
        }
        if unit == quote {
            // Backslashes before a quote are doubled, and the quote escaped.
            line.extend(std::iter::repeat_n(backslash, backslashes * 2 + 1));
        } else {
            line.extend(std::iter::repeat_n(backslash, backslashes));
        }
        backslashes = 0;
        line.push(unit);
    }
    // Backslashes before the closing quote are doubled.
    line.extend(std::iter::repeat_n(backslash, backslashes * 2));
    line.push(quote);
}

#[cfg(windows)]
mod win {
    use std::{ffi::OsString, iter, os::windows::ffi::OsStrExt, ptr};

    use std::ffi::c_void;

    const SW_SHOWNORMAL: i32 = 1;
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONWARNING: u32 = 0x0000_0030;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn IsUserAnAdmin() -> i32;
        fn ShellExecuteW(
            hwnd: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }

    fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain(iter::once(0)).collect()
    }

    pub fn ensure(args: &[OsString]) {
        // SAFETY: no arguments; reads this process's token.
        if unsafe { IsUserAnAdmin() } != 0 {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let file = wide(&exe);
        let mut parameters = super::command_line(args);
        parameters.push(0);
        let directory = std::env::current_dir().ok().map(wide);
        let operation = wide("runas");
        // SAFETY: every pointer is a NUL-terminated UTF-16 string that
        // outlives the call (or null for the optional directory).
        let result = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                parameters.as_ptr(),
                directory.as_ref().map_or(ptr::null(), |directory| directory.as_ptr()),
                SW_SHOWNORMAL,
            )
        };
        // Above 32 is success: the elevated dove takes over.
        if result > 32 {
            std::process::exit(0);
        }
        let text = wide(
            "dove runs as administrator, so the profiler can record without asking each time.\n\n\
             Start dove again and choose Yes when Windows asks.",
        );
        let caption = wide("dove");
        // SAFETY: NUL-terminated strings that outlive the call; no owner window.
        unsafe { MessageBoxW(ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONWARNING) };
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use std::path::PathBuf;

    fn line(args: &[&str]) -> String {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        String::from_utf16(&command_line(&args)).unwrap()
    }

    #[test]
    fn quoting_round_trips_spaces_quotes_and_trailing_backslashes() {
        assert_eq!(line(&["--new-instance", r"C:\code\kestrel"]), r"--new-instance C:\code\kestrel");
        assert_eq!(line(&[r"C:\My Code\kestrel"]), r#""C:\My Code\kestrel""#);
        // A trailing backslash inside quotes must not escape the closing quote.
        assert_eq!(line(&[r"--cwd=C:\My Code\"]), r#""--cwd=C:\My Code\\""#);
        assert_eq!(line(&[r#"say "hi""#]), r#""say \"hi\"""#);
        assert_eq!(line(&[""]), r#""""#);
    }

    #[test]
    fn relaunch_keeps_flags_folder_and_where_it_came_from() {
        let args = Args {
            new_instance: true,
            folder: Some(PathBuf::from(r"C:\code\kestrel")),
            ..Args::default()
        };
        let relaunch = relaunch_args(&args, Path::new(r"C:\Users\me"));
        assert_eq!(
            relaunch,
            [r"--new-instance", r"--cwd=C:\Users\me", r"C:\code\kestrel"].map(OsString::from)
        );
        // A launch that was itself relaunched keeps its original directory.
        let again = crate::projects::instance::parse_args(relaunch);
        assert_eq!(again.cwd.as_deref(), Some(Path::new(r"C:\Users\me")));
        assert_eq!(relaunch_args(&again, Path::new(r"C:\Windows\System32"))[1], OsString::from(r"--cwd=C:\Users\me"));
    }
}
