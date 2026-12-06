//! A spawned command and every process it starts, as one unit that can be
//! counted and killed.
//!
//! - **Windows:** a Job Object that kills its processes when closed. The child
//!   must be created suspended ([`CREATION_FLAGS`]); [`ProcessTree::adopt`]
//!   assigns it to the job and only then resumes it, so nothing it starts can
//!   escape the job.
//! - **Unix:** the child leads a new process group (`process_group(0)` on its
//!   `Command`); the group is sent SIGKILL.

/// Creation flags for a child that [`ProcessTree::adopt`] will take over:
/// suspended until it is in the job, and without a console window.
#[cfg(windows)]
pub const CREATION_FLAGS: u32 = windows_sys::Win32::System::Threading::CREATE_SUSPENDED
    | windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
#[cfg(not(windows))]
pub const CREATION_FLAGS: u32 = 0;

/// Prepares `command` so its child can be adopted.
pub(crate) fn prepare(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATION_FLAGS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

pub use imp::ProcessTree;

/// What a tree started over its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spawned {
    /// Processes, the first one included.
    pub count: u64,
    /// CPU time (user and kernel) of all of them together.
    pub cpu: std::time::Duration,
}

/// A look at a tree's processes: who runs in it, and the work done so far.
/// Two looks tell whether it worked in between ([`Census::worked_since`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Census {
    /// The processes running in it, in ascending order.
    pub pids: Vec<u32>,
    /// CPU time (user and kernel): on Windows of every process the tree
    /// ever held, on Unix of those running now. On Unix the tree is the
    /// command's process group: what a process does after it left the
    /// group (a daemon that started a session of its own) is not counted.
    pub cpu: std::time::Duration,
    /// Processes started in all, where the platform counts them (Windows).
    pub started: Option<u64>,
    /// One of them is stopped by a signal (Unix), as a process is that
    /// reads the terminal from the background.
    pub stopped: bool,
}

impl Census {
    /// The share of one core a program at rest may use (timers, a poll
    /// loop) and still count as idle.
    const IDLE_CPU: f64 = 0.05;

    /// Whether the tree worked between `before` and this look, taken
    /// `apart` later: its processes changed, or it used more CPU time than
    /// a program at rest does.
    pub fn worked_since(&self, before: &Census, apart: std::time::Duration) -> bool {
        self.pids != before.pids
            || self.started != before.started
            || self.cpu < before.cpu
            || (self.cpu - before.cpu).as_secs_f64() > apart.as_secs_f64() * Self::IDLE_CPU
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
        self.release();
    }
}

#[cfg(windows)]
mod imp {
    use std::{ffi::OsString, io, mem, os::windows::ffi::OsStringExt, os::windows::io::AsRawHandle, process::Child, ptr};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
                JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
                JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
                TerminateJobObject,
            },
            Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
        },
    };

    // Resumes every thread of a process; ntdll's, as Windows has no
    // documented call for it short of a snapshot of every thread on the
    // system (which costs a fifth of a second on a busy machine, per command).
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    /// The command's Job Object.
    pub struct ProcessTree {
        /// The job handle (an address, so the tree is `Send` and `Sync`).
        job: usize,
    }

    impl ProcessTree {
        /// Puts `child` (created with [`super::CREATION_FLAGS`]) into a new
        /// job and resumes it.
        pub fn adopt(child: &Child) -> io::Result<Self> {
            // SAFETY: plain Win32 calls on handles this function owns or
            // borrows from `child`, which outlives the call.
            unsafe {
                let job = CreateJobObjectW(ptr::null(), ptr::null());
                if job.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let tree = ProcessTree { job: job as usize };
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    mem::size_of_val(&limits) as u32,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) == 0 {
                    return Err(io::Error::last_os_error());
                }
                resume(child)?;
                Ok(tree)
            }
        }

        /// Kills every process in the tree.
        pub fn kill(&self) {
            // SAFETY: the job handle is open until `release`.
            unsafe {
                TerminateJobObject(self.handle(), 1);
            }
        }

        /// The ids of the processes in the tree (console hosts included);
        /// when they can't be listed, how many there are.
        fn ids(&self) -> Result<Vec<u32>, usize> {
            #[repr(C)]
            struct List {
                head: JOBOBJECT_BASIC_PROCESS_ID_LIST,
                more: [usize; 255],
            }
            let mut list = List { head: JOBOBJECT_BASIC_PROCESS_ID_LIST::default(), more: [0; 255] };
            // SAFETY: `list` is a writable buffer of the size passed.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle(),
                    JobObjectBasicProcessIdList,
                    (&raw mut list).cast(),
                    mem::size_of::<List>() as u32,
                    ptr::null_mut(),
                )
            } != 0;
            if !ok {
                return Err(list.head.NumberOfAssignedProcesses as usize);
            }
            let listed = (list.head.NumberOfProcessIdsInList as usize).min(256);
            let ids = std::iter::once(list.head.ProcessIdList[0]).chain(list.more.iter().copied()).take(listed);
            Ok(ids.map(|pid| pid as u32).collect())
        }

        /// How many processes are still running in the tree (console hosts
        /// excluded); `None` when that can't be told.
        pub fn live_count(&self) -> Option<usize> {
            match self.ids() {
                Ok(ids) => Some(ids.into_iter().filter(|&pid| !is_console_host(pid)).count()),
                Err(assigned) => (assigned > 0).then_some(assigned),
            }
        }

        /// The tree's processes now and the work done in it so far, from
        /// the job's list and accounting.
        pub fn census(&self) -> Option<super::Census> {
            let spawned = self.spawned()?;
            let mut pids = self.ids().ok()?;
            pids.sort_unstable();
            Some(super::Census { pids, cpu: spawned.cpu, started: Some(spawned.count), stopped: false })
        }

        /// What the tree has started in all, from the job's accounting.
        pub fn spawned(&self) -> Option<super::Spawned> {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: `info` is a writable buffer of the size passed.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    mem::size_of_val(&info) as u32,
                    ptr::null_mut(),
                )
            } != 0;
            // The times are in 100 ns units.
            let ticks = u64::try_from(info.TotalUserTime.saturating_add(info.TotalKernelTime)).unwrap_or(0);
            let cpu = std::time::Duration::from_nanos(ticks.saturating_mul(100));
            ok.then_some(super::Spawned { count: u64::from(info.TotalProcesses), cpu })
        }

        pub(super) fn release(&mut self) {
            if self.job != 0 {
                // SAFETY: closing the handle this tree owns, once.
                unsafe {
                    CloseHandle(self.handle());
                }
                self.job = 0;
            }
        }

        fn handle(&self) -> HANDLE {
            self.job as HANDLE
        }
    }

    /// Resumes `child`, created suspended.
    fn resume(child: &Child) -> io::Result<()> {
        // SAFETY: `child`'s process handle is open while it is borrowed.
        let status = unsafe { NtResumeProcess(child.as_raw_handle() as HANDLE) };
        if status >= 0 { Ok(()) } else { Err(io::Error::other(format!("could not resume process {} (status {status:#x})", child.id()))) }
    }

    /// `conhost.exe`, which Windows starts for each console program and
    /// which goes away with it.
    fn is_console_host(pid: u32) -> bool {
        // SAFETY: a query-only process handle, closed here; the name buffer
        // is sized as passed.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return false;
            }
            let mut buffer = [0u16; 1024];
            let mut len = buffer.len() as u32;
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut len) != 0;
            CloseHandle(process);
            ok && OsString::from_wide(&buffer[..len as usize])
                .to_string_lossy()
                .rsplit(['\\', '/'])
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("conhost.exe"))
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::{io, process::Child};

    /// The command's process group.
    pub struct ProcessTree {
        pgid: libc::pid_t,
        /// The group's members as last listed, to list them again without
        /// reading every process on the machine.
        #[cfg(target_os = "linux")]
        known: std::sync::Mutex<Known>,
    }

    impl ProcessTree {
        /// Takes over `child`, which must lead its own process group.
        pub fn adopt(child: &Child) -> io::Result<Self> {
            let pgid = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
            Ok(ProcessTree {
                pgid,
                #[cfg(target_os = "linux")]
                known: std::sync::Mutex::default(),
            })
        }

        /// Kills every process in the group.
        pub fn kill(&self) {
            // SAFETY: signalling a process group this tree owns.
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
        }

        /// How many processes are still running in the group; `None` when
        /// some are but the platform can't count them.
        pub fn live_count(&self) -> Option<usize> {
            if let Some(count) = count_group(self.pgid) {
                return Some(count);
            }
            // SAFETY: signal 0 only checks that the group exists.
            let alive = unsafe { libc::kill(-self.pgid, 0) } == 0;
            if alive { None } else { Some(0) }
        }

        /// What the group has started in all: not counted here (the
        /// spawn-cost note is for Windows, where starting a program is slow).
        pub fn spawned(&self) -> Option<super::Spawned> {
            None
        }

        /// The group's processes now and the CPU time they have used;
        /// `None` where the platform can't list them, or can't ask one of
        /// them what it used.
        #[cfg(not(target_os = "linux"))]
        pub fn census(&self) -> Option<super::Census> {
            census(self.pgid)
        }

        /// The group's processes now and the CPU time they have used. A
        /// wait asks several times a second: between two readings of all
        /// of `/proc`, [`RESCAN`] apart, only the members known and what
        /// they started since are read.
        #[cfg(target_os = "linux")]
        pub fn census(&self) -> Option<super::Census> {
            let mut known = self.known.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let fresh = known.scanned.is_some_and(|at| at.elapsed() < RESCAN);
            let members = if fresh && *LISTS_CHILDREN {
                followed(&known.pids, self.pgid)
            } else {
                known.scanned = Some(std::time::Instant::now());
                members(self.pgid)?
            };
            known.pids = members.iter().map(|member| member.pid).collect();
            Some(census_of(&members))
        }

        pub(super) fn release(&mut self) {}
    }

    /// The members of a group as last listed, and when all of `/proc` was
    /// last read for them.
    #[cfg(target_os = "linux")]
    #[derive(Default)]
    struct Known {
        pids: Vec<u32>,
        scanned: Option<std::time::Instant>,
    }

    /// How long a group's members are followed from the ones known before
    /// all of `/proc` is read again, for a member no known one started (a
    /// process whose parent has gone).
    #[cfg(target_os = "linux")]
    const RESCAN: std::time::Duration = std::time::Duration::from_secs(5);

    /// Whether this kernel lists a thread's children
    /// (`/proc/<pid>/task/<tid>/children`, `CONFIG_PROC_CHILDREN`). Without
    /// it a group can only be listed by reading every process.
    #[cfg(target_os = "linux")]
    static LISTS_CHILDREN: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::path::Path::new("/proc/thread-self/children").exists());

    /// The live members of group `pgid` among `known` and everything they
    /// started, however deep.
    #[cfg(target_os = "linux")]
    fn followed(known: &[u32], pgid: libc::pid_t) -> Vec<Member> {
        let mut members = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut queue = known.to_vec();
        while let Some(pid) = queue.pop() {
            if !seen.insert(pid) {
                continue;
            }
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
            // A child that left the group took its own children with it.
            let Some(member) = member(pid, &stat, pgid) else { continue };
            members.push(member);
            let Ok(threads) = std::fs::read_dir(format!("/proc/{pid}/task")) else { continue };
            for thread in threads.flatten() {
                if let Ok(children) = std::fs::read_to_string(thread.path().join("children")) {
                    queue.extend(children.split_whitespace().filter_map(|child| child.parse::<u32>().ok()));
                }
            }
        }
        members
    }

    /// A live (not zombie) member of a process group.
    #[cfg(target_os = "linux")]
    struct Member {
        pid: u32,
        /// Stopped by a signal (state `T`).
        stopped: bool,
        /// CPU time used, user and kernel, in clock ticks.
        ticks: u64,
    }

    /// `stat`, the text of `/proc/<pid>/stat`, when it is a live member of
    /// process group `pgid`.
    #[cfg(target_os = "linux")]
    fn member(pid: u32, stat: &str, pgid: libc::pid_t) -> Option<Member> {
        // `pid (comm) state ppid pgrp session tty tpgid flags minflt cminflt
        // majflt cmajflt utime stime ...`; comm may hold spaces.
        let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace();
        let state = fields.next()?;
        let pgrp = fields.nth(1)?.parse::<libc::pid_t>().ok()?;
        if pgrp != pgid || state == "Z" || state == "X" {
            return None;
        }
        let user = fields.nth(8).and_then(|field| field.parse::<u64>().ok()).unwrap_or(0);
        let kernel = fields.next().and_then(|field| field.parse::<u64>().ok()).unwrap_or(0);
        Some(Member { pid, stopped: state == "T", ticks: user.saturating_add(kernel) })
    }

    /// The live (not zombie) members of process group `pgid`, from `/proc`.
    #[cfg(target_os = "linux")]
    fn members(pgid: libc::pid_t) -> Option<Vec<Member>> {
        let entries = std::fs::read_dir("/proc").ok()?;
        let members = entries
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
                let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
                member(pid, &stat, pgid)
            })
            .collect();
        Some(members)
    }

    #[cfg(target_os = "linux")]
    fn count_group(pgid: libc::pid_t) -> Option<usize> {
        members(pgid).map(|members| members.len())
    }

    #[cfg(target_os = "linux")]
    fn census_of(members: &[Member]) -> super::Census {
        // SAFETY: `sysconf` only reads a system constant.
        let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|&ticks| ticks > 0).unwrap_or(100);
        let ticks = members.iter().fold(0u64, |sum, member| sum.saturating_add(member.ticks));
        let mut pids: Vec<u32> = members.iter().map(|member| member.pid).collect();
        pids.sort_unstable();
        super::Census {
            pids,
            cpu: std::time::Duration::from_millis(ticks.saturating_mul(1000) / per_second),
            started: None,
            stopped: members.iter().any(|member| member.stopped),
        }
    }

    /// The members of process group `pgid`, zombies included, from
    /// libproc; `None` when it lists none (the call failed) or fills the
    /// buffer.
    #[cfg(target_os = "macos")]
    fn listed(pgid: libc::pid_t) -> Option<Vec<libc::pid_t>> {
        let mut pids: Vec<libc::pid_t> = vec![0; 1024];
        let size = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
        // SAFETY: the buffer holds `size` bytes.
        let listed = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), size) };
        let listed = usize::try_from(listed).ok().filter(|&listed| listed > 0 && listed < pids.len())?;
        pids.truncate(listed);
        pids.retain(|&pid| pid > 0);
        Some(pids)
    }

    /// The live (not zombie) members of process group `pgid`.
    #[cfg(target_os = "macos")]
    fn count_group(pgid: libc::pid_t) -> Option<usize> {
        let live = listed(pgid)?.into_iter().filter(|&pid| status(pid).is_some_and(|status| status != libc::SZOMB));
        Some(live.count())
    }

    /// `pid`'s `p_stat` (`SRUN`, `SSTOP`, `SZOMB`, ...); `None` when it is
    /// gone.
    #[cfg(target_os = "macos")]
    fn status(pid: libc::pid_t) -> Option<u32> {
        // SAFETY: plain data, filled in by `proc_pidinfo`.
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let size = libc::c_int::try_from(std::mem::size_of_val(&info)).ok()?;
        // SAFETY: `info` holds `size` bytes.
        let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&raw mut info).cast(), size) };
        (filled == size).then_some(info.pbsi_status)
    }

    /// The CPU time `pid` has used, user and kernel, in Mach time units;
    /// `None` when it can't be read (the process is another user's, as a
    /// child under `sudo` is, or it is gone).
    #[cfg(target_os = "macos")]
    fn cpu_units(pid: libc::pid_t) -> Option<u64> {
        // SAFETY: plain data, filled in by `proc_pidinfo`.
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = libc::c_int::try_from(std::mem::size_of_val(&info)).ok()?;
        // SAFETY: `info` holds `size` bytes.
        let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
        (filled == size).then(|| info.pti_total_user.saturating_add(info.pti_total_system))
    }

    /// Mach time units as a duration: nanoseconds on Intel, 125/3 ns on
    /// Apple silicon, which is what the task times are counted in.
    #[cfg(target_os = "macos")]
    fn mach_time(units: u64) -> std::time::Duration {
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
        static TIMEBASE: std::sync::LazyLock<(u128, u128)> = std::sync::LazyLock::new(|| {
            let mut info = Timebase { numer: 0, denom: 0 };
            // SAFETY: `info` is the struct the call fills in.
            unsafe { mach_timebase_info(&raw mut info) };
            if info.numer == 0 || info.denom == 0 { (1, 1) } else { (u128::from(info.numer), u128::from(info.denom)) }
        });
        let (numer, denom) = *TIMEBASE;
        std::time::Duration::from_nanos(u64::try_from(u128::from(units) * numer / denom).unwrap_or(u64::MAX))
    }

    #[cfg(target_os = "macos")]
    fn census(pgid: libc::pid_t) -> Option<super::Census> {
        let mut census = super::Census::default();
        let mut units = 0u64;
        for pid in listed(pgid)? {
            let Some(status) = status(pid).filter(|&status| status != libc::SZOMB) else { continue };
            census.stopped |= status == libc::SSTOP;
            let used = match cpu_units(pid) {
                Some(used) => used,
                // It ended just now.
                None if self::status(pid).is_none_or(|status| status == libc::SZOMB) => continue,
                // A member that can't be asked may be the one working:
                // what the group does is not known.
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

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn count_group(_pgid: libc::pid_t) -> Option<usize> {
        None
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn census(_pgid: libc::pid_t) -> Option<super::Census> {
        None
    }

    #[cfg(all(test, target_os = "linux"))]
    mod tests {
        use super::member;

        #[test]
        fn a_stat_line_gives_the_group_member_its_state_and_cpu_time() {
            let stat = "4242 (my (odd) name) S 1 77 77 0 -1 4194304 120 0 0 0 31 12 0 0 20 0 1 0 100 200 300";
            let found = member(4242, stat, 77).unwrap();
            assert_eq!((found.pid, found.stopped, found.ticks), (4242, false, 43));
            assert!(member(4242, &stat.replace(") S ", ") T "), 77).unwrap().stopped);
            assert!(member(4242, stat, 78).is_none(), "another group's");
            assert!(member(4242, &stat.replace(") S ", ") Z "), 77).is_none(), "a zombie");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::Census;

    #[test]
    fn a_tree_worked_when_its_processes_changed_or_it_used_real_cpu_time() {
        let census = |pids: &[u32], cpu: u64, started: u64| Census {
            pids: pids.to_vec(),
            cpu: Duration::from_millis(cpu),
            started: Some(started),
            stopped: false,
        };
        let second = Duration::from_secs(1);
        let before = census(&[10, 11], 500, 2);
        assert!(!census(&[10, 11], 500, 2).worked_since(&before, second), "nothing moved");
        assert!(!census(&[10, 11], 540, 2).worked_since(&before, second), "a timer's worth of CPU time is rest");
        assert!(census(&[10, 11], 600, 2).worked_since(&before, second), "a tenth of a core is work");
        assert!(census(&[10, 12], 500, 2).worked_since(&before, second), "another process");
        assert!(census(&[10, 11], 500, 3).worked_since(&before, second), "one came and went in between");
        assert!(census(&[10], 100, 2).worked_since(&before, second), "the CPU time of the one that left went with it");
    }

    /// A wait looks at its tree several times a second, so on Linux most
    /// looks read only the members known and what they started: a process
    /// started between two looks is in the next one, one that ended is not.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_census_follows_what_the_tree_starts_and_ends() {
        use std::{
            os::unix::process::CommandExt,
            process::{Command, Stdio},
            time::Instant,
        };
        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 1; sleep 30 & sleep 30 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = command.spawn().unwrap();
        let tree = super::ProcessTree::adopt(&child).unwrap();
        let until = |what: &str, done: &dyn Fn(&Census) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let census = tree.census().expect("the group can be listed here");
                if done(&census) {
                    return census;
                }
                assert!(Instant::now() < deadline, "{what}: {census:?}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let leader = child.id();
        let first = until("the shell and its first sleep", &|census| census.pids.len() == 2 && census.pids.contains(&leader));
        let later = until("the shell and the two sleeps it started next", &|census| census.pids.len() == 3);
        assert!(later.pids.contains(&leader), "{later:?}");
        let ended = first.pids.iter().filter(|pid| !later.pids.contains(pid)).count();
        assert_eq!(ended, 1, "the first sleep ended: {first:?}, then {later:?}");
        tree.kill();
        let _ = child.wait();
    }
}
