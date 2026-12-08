//! dove runs as administrator on Windows, so the profiler's recorder (ETW,
//! through samply/xperf) works without asking each time.
//!
//! A launch without admin rights relaunches itself through UAC ("runas")
//! with the same folder and flags, and exits. It is done at startup rather
//! than with a `requireAdministrator` manifest: GPUI embeds its own manifest,
//! and a manifest would also make every test binary demand elevation.
//! Elsewhere dove runs as the user ([`dove_os::process::relaunch_elevated`]
//! is unsupported) and this does nothing.
//!
//! The persistence daemon (`dove --daemon`) is started by the elevated app,
//! so it inherits the rights. The automation harness (`DOVE_AUTOMATION=1`)
//! stays unelevated: its pipe client runs as a normal process, and an
//! elevated dove driven from an unelevated pipe would be a way around UAC.

use std::path::Path;

use crate::projects::instance::{Args, relaunch_args};

/// Make sure this process runs as administrator where dove does: relaunch
/// elevated and exit when it doesn't. Returns when it does (or under
/// automation, or on an OS where dove runs as the user).
pub fn ensure(args: &Args, cwd: &Path, automation: bool) {
    if automation || dove_os::process::is_elevated() {
        return;
    }
    let refused = "dove runs as administrator, so the profiler can record without asking each time.\n\n\
                   Start dove again and choose Yes when Windows asks.";
    match dove_os::process::relaunch_elevated(&relaunch_args(args, cwd), refused) {
        // The elevated dove takes over.
        Ok(()) => std::process::exit(0),
        Err(dove_os::Error::Unsupported(_)) => {}
        Err(_) => std::process::exit(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use std::{ffi::OsString, path::PathBuf};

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
