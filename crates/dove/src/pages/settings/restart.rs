//! "Restart now": dove starts itself again and quits. The new dove waits
//! for this one to be gone first (it would otherwise hand its folder to the
//! running dove and exit), then restores the projects, tasks and open files
//! as every launch does.

use std::time::{Duration, Instant};

use gpui_kit::App;

/// The variable that tells a restarted dove which process to wait for.
const WAIT_FOR: &str = "DOVE_RESTART_AFTER";

/// How long a restarted dove waits for the old one at most.
const PATIENCE: Duration = Duration::from_secs(20);

/// Start dove again with this launch's arguments, then quit; unsaved files
/// and agents at work ask first, as Quit does.
pub fn restart(cx: &mut App) {
    crate::projects::quit_then(restart_now, cx);
}

fn restart_now(cx: &mut App) {
    // An AppImage starts again from the image: its mount goes with this dove.
    let exe = match dove_os::process::appimage().map_or_else(std::env::current_exe, |image| Ok(image.to_path_buf())) {
        Ok(exe) => exe,
        Err(err) => {
            log::warn!("can't restart: no path to dove: {err}");
            return;
        }
    };
    let spawned = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(WAIT_FOR, std::process::id().to_string())
        .spawn();
    match spawned {
        Ok(_) => cx.quit(),
        Err(err) => log::warn!("can't restart dove: {err}"),
    }
}

/// In a dove started by [`restart`]: wait until the dove that started it
/// has quit. Call first thing in `main`.
pub fn wait_for_previous() {
    let Some(pid) = std::env::var(WAIT_FOR).ok().and_then(|pid| pid.parse::<u32>().ok()) else {
        return;
    };
    // Its children (terminals, agents) must not wait for anything.
    // SAFETY: called first thing in main, before any other thread starts.
    unsafe { std::env::remove_var(WAIT_FOR) };
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    let started = Instant::now();
    while started.elapsed() < PATIENCE {
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]));
        if system.process(pid).is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
