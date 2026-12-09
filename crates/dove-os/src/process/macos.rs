//! Process groups and counts from libproc.

use std::{mem, sync::LazyLock, time::Duration};

use super::Census;

/// libproc lists a group in one call: nothing to keep between looks.
pub(super) struct Group;

pub(super) fn group() -> Group {
    Group
}

/// The members of process group `pgid`, zombies included; `None` when it
/// lists none (the call failed) or fills the buffer.
fn listed(pgid: libc::pid_t) -> Option<Vec<libc::pid_t>> {
    let mut pids: Vec<libc::pid_t> = vec![0; 1024];
    let size = libc::c_int::try_from(mem::size_of_val(pids.as_slice())).ok()?;
    // SAFETY: the buffer holds `size` bytes.
    let listed = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), size) };
    let listed = usize::try_from(listed).ok().filter(|&listed| listed > 0 && listed < pids.len())?;
    pids.truncate(listed);
    pids.retain(|&pid| pid > 0);
    Some(pids)
}

/// The live (not zombie) members of process group `pgid`.
pub(super) fn count_group(pgid: libc::pid_t) -> Option<usize> {
    let live = listed(pgid)?.into_iter().filter(|&pid| status(pid).is_some_and(|status| status != libc::SZOMB));
    Some(live.count())
}

/// `pid`'s `p_stat` (`SRUN`, `SSTOP`, `SZOMB`, ...); `None` when it is gone.
fn status(pid: libc::pid_t) -> Option<u32> {
    // SAFETY: plain data, filled in by `proc_pidinfo`.
    let mut info: libc::proc_bsdshortinfo = unsafe { mem::zeroed() };
    let size = libc::c_int::try_from(mem::size_of_val(&info)).ok()?;
    // SAFETY: `info` holds `size` bytes.
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&raw mut info).cast(), size) };
    (filled == size).then_some(info.pbsi_status)
}

/// `pid`'s task info (CPU times, thread count); `None` when it can't be read
/// (the process is another user's, as a child under `sudo` is, or it is gone).
fn task_info(pid: libc::pid_t) -> Option<libc::proc_taskinfo> {
    // SAFETY: plain data, filled in by `proc_pidinfo`.
    let mut info: libc::proc_taskinfo = unsafe { mem::zeroed() };
    let size = libc::c_int::try_from(mem::size_of_val(&info)).ok()?;
    // SAFETY: `info` holds `size` bytes.
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
    (filled == size).then_some(info)
}

/// Mach time units as a duration: nanoseconds on Intel, 125/3 ns on Apple
/// silicon, which is what the task times are counted in.
fn mach_time(units: u64) -> Duration {
    /// `mach_timebase_info_data_t`: a Mach time unit is `numer / denom`
    /// nanoseconds.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    // libSystem's (the `libc` crate's declaration is deprecated).
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }
    static TIMEBASE: LazyLock<(u128, u128)> = LazyLock::new(|| {
        let mut info = Timebase { numer: 0, denom: 0 };
        // SAFETY: `info` is the struct the call fills in.
        unsafe { mach_timebase_info(&raw mut info) };
        if info.numer == 0 || info.denom == 0 { (1, 1) } else { (u128::from(info.numer), u128::from(info.denom)) }
    });
    let (numer, denom) = *TIMEBASE;
    Duration::from_nanos(u64::try_from(u128::from(units) * numer / denom).unwrap_or(u64::MAX))
}

pub(super) fn census(pgid: libc::pid_t, _group: &Group) -> Option<Census> {
    let mut census = Census::default();
    let mut units = 0u64;
    for pid in listed(pgid)? {
        let Some(state) = status(pid).filter(|&state| state != libc::SZOMB) else { continue };
        census.stopped |= state == libc::SSTOP;
        let used = match task_info(pid) {
            Some(info) => info.pti_total_user.saturating_add(info.pti_total_system),
            // It ended just now.
            None if status(pid).is_none_or(|state| state == libc::SZOMB) => continue,
            // A member that can't be asked may be the one working: what the
            // group does is not known.
            None => return None,
        };
        units = units.saturating_add(used);
        if let Ok(pid) = u32::try_from(pid) {
            census.pids.push(pid);
        }
    }
    census.pids.sort_unstable();
    census.cpu = mach_time(units);
    Some(census)
}

pub(super) fn threads(pid: u32) -> Option<u32> {
    let info = task_info(libc::pid_t::try_from(pid).ok()?)?;
    u32::try_from(info.pti_threadnum).ok()
}

/// Who holds the terminal `pid` runs in, from its BSD info.
pub(super) fn foreground(pid: u32) -> Option<super::Foreground> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: plain data, filled in by `proc_pidinfo`.
    let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
    let size = libc::c_int::try_from(mem::size_of_val(&info)).ok()?;
    // SAFETY: `info` holds `size` bytes.
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if filled != size {
        return None;
    }
    super::foreground_of(i64::from(info.pbi_pgid), libc::pid_t::try_from(info.e_tpgid).map_or(-1, i64::from))
}

/// Open file descriptors, from the size libproc asks for their list.
pub(super) fn handles(pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: a null buffer only asks for the size the list needs.
    let size = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let size = usize::try_from(size).ok().filter(|&size| size > 0)?;
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(size / mem::size_of::<libc::proc_fdinfo>() + 16);
    let capacity = libc::c_int::try_from(fds.capacity() * mem::size_of::<libc::proc_fdinfo>()).ok()?;
    // SAFETY: the buffer holds `capacity` bytes; the call writes whole entries.
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), capacity) };
    let filled = usize::try_from(filled).ok().filter(|&filled| filled > 0)?;
    u32::try_from(filled / mem::size_of::<libc::proc_fdinfo>()).ok()
}

/// `lsof`, which every macOS has.
pub(super) fn listening_pid(port: u16) -> Option<u32> {
    super::unix::output("lsof", &["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
        .ok()?
        .lines()
        .find_map(|line| line.trim().parse().ok())
}
