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

        /// How many processes are still running in the tree (console hosts
        /// excluded); `None` when that can't be told.
        pub fn live_count(&self) -> Option<usize> {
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
            let assigned = list.head.NumberOfAssignedProcesses as usize;
            if !ok {
                return (assigned > 0).then_some(assigned);
            }
            let listed = (list.head.NumberOfProcessIdsInList as usize).min(256);
            let ids = std::iter::once(list.head.ProcessIdList[0]).chain(list.more.iter().copied()).take(listed);
            Some(ids.filter(|&pid| !is_console_host(pid as u32)).count())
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
    }

    impl ProcessTree {
        /// Takes over `child`, which must lead its own process group.
        pub fn adopt(child: &Child) -> io::Result<Self> {
            let pgid = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
            Ok(ProcessTree { pgid })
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

        pub(super) fn release(&mut self) {}
    }

    /// The live (not zombie) members of process group `pgid`, from `/proc`.
    #[cfg(target_os = "linux")]
    fn count_group(pgid: libc::pid_t) -> Option<usize> {
        let entries = std::fs::read_dir("/proc").ok()?;
        let count = entries
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit())))
            .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
            .filter(|stat| {
                // `pid (comm) state ppid pgrp ...`; comm may hold spaces.
                let Some(after) = stat.rfind(')').map(|at| &stat[at + 1..]) else { return false };
                let mut fields = after.split_whitespace();
                let state = fields.next();
                let pgrp = fields.nth(1).and_then(|field| field.parse::<libc::pid_t>().ok());
                pgrp == Some(pgid) && state != Some("Z") && state != Some("X")
            })
            .count();
        Some(count)
    }

    /// The live (not zombie) members of process group `pgid`, from libproc;
    /// `None` when it lists none (the call failed) or fills the buffer.
    #[cfg(target_os = "macos")]
    fn count_group(pgid: libc::pid_t) -> Option<usize> {
        let mut pids: Vec<libc::pid_t> = vec![0; 1024];
        let size = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
        // SAFETY: the buffer holds `size` bytes.
        let listed = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), size) };
        let listed = usize::try_from(listed).ok().filter(|&listed| listed > 0 && listed < pids.len())?;
        Some(pids[..listed].iter().filter(|&&pid| pid > 0 && is_live(pid)).count())
    }

    /// Whether `pid` runs and is no zombie.
    #[cfg(target_os = "macos")]
    fn is_live(pid: libc::pid_t) -> bool {
        // SAFETY: plain data, filled in by `proc_pidinfo`.
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let Ok(size) = libc::c_int::try_from(std::mem::size_of_val(&info)) else { return false };
        // SAFETY: `info` holds `size` bytes.
        let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&raw mut info).cast(), size) };
        filled == size && info.pbsi_status != libc::SZOMB
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn count_group(_pgid: libc::pid_t) -> Option<usize> {
        None
    }
}
