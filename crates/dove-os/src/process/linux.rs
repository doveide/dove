//! Process groups, counts and sockets from `/proc`.

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use super::Census;

/// A group's members as last listed, to list them again without reading
/// every process on the machine.
#[derive(Default)]
pub(super) struct Group {
    known: Mutex<Known>,
}

pub(super) fn group() -> Group {
    Group::default()
}

/// The members of a group as last listed, and when all of `/proc` was last
/// read for them.
#[derive(Default)]
struct Known {
    pids: Vec<u32>,
    scanned: Option<Instant>,
}

/// How long a group's members are followed from the ones known before all
/// of `/proc` is read again, for a member no known one started (a process
/// whose parent has gone).
const RESCAN: Duration = Duration::from_secs(5);

/// Whether this kernel lists a thread's children
/// (`/proc/<pid>/task/<tid>/children`, `CONFIG_PROC_CHILDREN`). Without it a
/// group can only be listed by reading every process.
static LISTS_CHILDREN: LazyLock<bool> = LazyLock::new(|| Path::new("/proc/thread-self/children").exists());

/// The group's processes now and the CPU time they have used. A wait asks
/// several times a second: between two readings of all of `/proc`,
/// [`RESCAN`] apart, only the members known and what they started since are
/// read.
pub(super) fn census(pgid: libc::pid_t, group: &Group) -> Option<Census> {
    let mut known = group.known.lock().unwrap_or_else(PoisonError::into_inner);
    let fresh = known.scanned.is_some_and(|at| at.elapsed() < RESCAN);
    let members = if fresh && *LISTS_CHILDREN {
        followed(&known.pids, pgid)
    } else {
        known.scanned = Some(Instant::now());
        members(pgid)?
    };
    known.pids = members.iter().map(|member| member.pid).collect();
    Some(census_of(&members))
}

pub(super) fn count_group(pgid: libc::pid_t, _group: &Group) -> Option<usize> {
    members(pgid).map(|members| members.len())
}

pub(super) fn kill_group(pgid: libc::pid_t, _group: &Group) {
    // SAFETY: signalling a process group this tree owns.
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
    }
}

/// The live members of group `pgid` among `known` and everything they
/// started, however deep.
fn followed(known: &[u32], pgid: libc::pid_t) -> Vec<Member> {
    let mut members = Vec::new();
    let mut seen = BTreeSet::new();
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
struct Member {
    pid: u32,
    /// Stopped by a signal (state `T`).
    stopped: bool,
    /// CPU time used, user and kernel, in clock ticks.
    ticks: u64,
}

/// `stat`, the text of `/proc/<pid>/stat`, when it is a live member of
/// process group `pgid`.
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

/// The numeric entries of `/proc`.
fn pids() -> Option<impl Iterator<Item = u32>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    Some(entries.flatten().filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok()))
}

/// The live (not zombie) members of process group `pgid`, from `/proc`.
fn members(pgid: libc::pid_t) -> Option<Vec<Member>> {
    let members = pids()?
        .filter_map(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            member(pid, &stat, pgid)
        })
        .collect();
    Some(members)
}

fn census_of(members: &[Member]) -> Census {
    // SAFETY: `sysconf` only reads a system constant.
    let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|&ticks| ticks > 0).unwrap_or(100);
    let ticks = members.iter().fold(0u64, |sum, member| sum.saturating_add(member.ticks));
    let mut pids: Vec<u32> = members.iter().map(|member| member.pid).collect();
    pids.sort_unstable();
    Census {
        pids,
        cpu: Duration::from_millis(ticks.saturating_mul(1000) / per_second),
        started: None,
        stopped: members.iter().any(|member| member.stopped),
    }
}

fn count_entries(dir: &str) -> Option<u32> {
    u32::try_from(std::fs::read_dir(dir).ok()?.count()).ok()
}

pub(super) fn threads(pid: u32) -> Option<u32> {
    count_entries(&format!("/proc/{pid}/task"))
}

pub(super) fn handles(pid: u32) -> Option<u32> {
    count_entries(&format!("/proc/{pid}/fd"))
}

pub(super) fn foreground(pid: u32) -> Option<super::Foreground> {
    let (group, terminal) = super::stat_groups(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?;
    super::foreground_of(group, terminal)
}

/// The listening socket's inode from `/proc/net/tcp{,6}`, then the process
/// holding a descriptor on it. No `lsof` needed (minimal systems lack it).
pub(super) fn listening_pid(port: u16) -> Option<u32> {
    let inodes: Vec<u64> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|table| std::fs::read_to_string(table).ok())
        .flat_map(|text| super::proc_net_listeners(&text, port))
        .collect();
    if inodes.is_empty() {
        return None;
    }
    let wanted: Vec<String> = inodes.iter().map(|inode| format!("socket:[{inode}]")).collect();
    pids()?.find(|pid| {
        std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
            fds.flatten().any(|fd| {
                std::fs::read_link(fd.path()).is_ok_and(|target| wanted.iter().any(|wanted| target.as_os_str() == wanted.as_str()))
            })
        })
    })
}

#[cfg(test)]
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
