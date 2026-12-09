//! Running dove as administrator on Windows, when Settings › General › Run
//! Dove as administrator is on (off by default), so the profiler's recorder
//! (ETW, through samply/xperf) works without asking each time. Off, dove
//! runs as the user and samply's own elevated helper asks Windows for
//! approval on each recording.
//!
//! It stays off by default because Windows (UIPI) blocks dragging files and
//! folders from File Explorer, which runs as the user, into a program that
//! runs as administrator: no drop reaches an elevated dove.
//!
//! When it is on, a launch without admin rights relaunches itself through
//! UAC ("runas") with the same folder and flags, and exits; declining UAC
//! leaves this launch running as the user. The setting is read at startup,
//! so a change applies the next time dove starts. It is done at startup
//! rather than with a `requireAdministrator` manifest: GPUI embeds its own
//! manifest, and a manifest would also make every test binary demand
//! elevation. Elsewhere dove runs as the user
//! ([`dove_os::process::relaunch_elevated`] is unsupported) and this does
//! nothing.
//!
//! The persistence daemon (`dove --daemon`) only runs with the user's own
//! rights: an elevated dove keeps its terminals itself, so they end when it
//! closes ([`dove_remote::daemon::usable`]). The automation harness
//! (`DOVE_AUTOMATION=1`) stays unelevated: its pipe client runs as a normal
//! process, and an elevated dove driven from an unelevated pipe would be a
//! way around UAC.

use std::path::Path;

use crate::{
    pages::settings::general::RUN_AS_ADMIN,
    projects::instance::{Args, relaunch_args},
};

/// Relaunch as administrator, when asked to: the setting is on, this
/// launch is neither elevated already nor under automation, and the account
/// is an administrator's (a standard account would run as someone else).
pub fn ensure(args: &Args, cwd: &Path, automation: bool) {
    let wanted = || crate::settings::store::get::<bool>(RUN_AS_ADMIN, None);
    if !relaunches(automation, wanted, dove_os::process::is_elevated, dove_os::process::can_elevate) {
        return;
    }
    let refused = "Dove is set to run as administrator, so the profiler can record without asking each time. \
                   It runs without administrator rights this time.\n\n\
                   To stop being asked when Dove starts, turn off Settings › General › Run Dove as administrator.";
    // Declined (the message above is shown) or unsupported: go on as the user.
    if dove_os::process::relaunch_elevated(&relaunch_args(args, cwd), refused).is_ok() {
        // The elevated dove takes over.
        std::process::exit(0);
    }
}

/// Whether a launch relaunches as administrator: only with the setting on
/// (`wanted`), outside automation, when not elevated already, and when the
/// account `can_elevate` itself. The setting and the rights are only looked
/// up when they decide.
fn relaunches(
    automation: bool,
    wanted: impl FnOnce() -> bool,
    elevated: impl FnOnce() -> bool,
    can_elevate: impl FnOnce() -> bool,
) -> bool {
    !automation && wanted() && !elevated() && can_elevate()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use std::{ffi::OsString, path::PathBuf};

    #[test]
    fn relaunches_only_when_the_setting_asks() {
        // Off (the default): never, elevated or not.
        assert!(!relaunches(false, || false, || false, || true));
        assert!(!relaunches(false, || false, || true, || true));
        // On: only a launch that isn't elevated yet.
        assert!(relaunches(false, || true, || false, || true));
        assert!(!relaunches(false, || true, || true, || true));
        // Automation never does, whatever the setting says.
        assert!(!relaunches(true, || true, || false, || true));
        // A standard account doesn't: it would run as another account.
        assert!(!relaunches(false, || true, || false, || false));
        // The default is off.
        let setting = crate::settings::registry::find(RUN_AS_ADMIN).expect("the setting is registered");
        assert_eq!(setting.default.value(), serde_json::Value::Bool(false));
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
