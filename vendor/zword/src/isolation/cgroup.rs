// FFI: getxattr (whether systemd delegated a cgroup) and, in a worker
// between fork and exec, open, write, getpid and close (moving the child
// into its cgroup). None of them is reachable from file contents.
#![allow(unsafe_code)]
//! A cgroup v2 memory limit for each Linux worker, on top of `RLIMIT_DATA`.
//!
//! Layout. A non-root cgroup may hold processes or enable a domain
//! controller such as `memory` for its children, not both (the "no internal
//! processes" rule of `Documentation/admin-guide/cgroup-v2.rst`; writing
//! `+memory` fails with `EBUSY`). A systemd unit with `Delegate=memory`
//! starts the server in the unit's own cgroup, `base`, with the controller
//! available there but not enabled for children, and it cannot be enabled
//! while the server sits in `base`. So, once and before the first worker,
//! the server moves itself into the leaf `base/supervisor` and enables
//! `memory` on `base` (systemd's delegation layout,
//! systemd.io/CGROUP_DELEGATION). Each worker gets a sibling leaf
//! `base/zword-worker-<server>-<slot>-<generation>` with `memory.max` and
//! `memory.swap.max` 0, made before the worker is started.
//!
//! The worker enters its leaf before it runs: the child writes itself into
//! the leaf's `cgroup.procs` between fork and exec (`pre_exec`), so the
//! worker program never runs outside the leaf and no worker ever sits in
//! `base`. Linux 5.7 can start a process in a cgroup directly (`clone3`
//! with `CLONE_INTO_CGROUP`), but the standard library's `Command` does not
//! offer it; the forked child runs only that write before exec. A
//! `pre_exec` hook makes `Command` fork instead of using `posix_spawn`.
//!
//! Where the leaves go:
//! - The server's own cgroup already enables `memory` for its children:
//!   only the root cgroup can, since the rule above exempts it. Leaves go
//!   below it, as before.
//! - The server is in a leaf named `supervisor` (a server started again in
//!   a unit prepared before): `base` is that leaf's parent.
//! - Otherwise `base` is the server's own cgroup, which the server leaves
//!   for `base/supervisor` (made if missing).
//!
//! Refused, with the reason, so that workers keep `RLIMIT_DATA` only: no
//! unified hierarchy; the root cgroup without `memory` enabled; a unit
//! (`.service`, `.scope`, `.slice`) of the systemd system manager that it
//! did not delegate (no `user.delegate` or `trusted.delegate` attribute,
//! which systemd 251 and later set), since systemd owns the tree below such
//! a unit and may turn its controllers off; `memory` not available in
//! `base`; another process in `base`, which would keep `memory` from being
//! enabled; or a write the kernel refuses. A user manager (systemd 255 at
//! least) marks none of the units it delegates, so there an unmarked unit
//! is used and the startup note says the mark is missing. The server moves
//! itself only when nothing else in `base` stops the change.

use std::{
    ffi::{CStr, CString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const ROOT: &str = "/sys/fs/cgroup";
const SUPERVISOR: &str = "supervisor";
const WORKER_PREFIX: &str = "zword-worker-";

/// What a cgroup v2 filesystem does: the kernel's, or a fake one in tests.
trait Cgroupfs {
    fn read(&self, path: &Path) -> io::Result<String>;
    /// Write to an interface file that exists; never creates one.
    fn write(&self, path: &Path, value: &str) -> io::Result<()>;
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    fn remove_dir(&self, path: &Path) -> io::Result<()>;
    /// Names of the child cgroups.
    fn children(&self, path: &Path) -> io::Result<Vec<String>>;
    /// Whether systemd delegated this cgroup.
    fn delegated(&self, path: &Path) -> bool;
    /// Whether a process may still exist.
    fn alive(&self, pid: u32) -> bool;
}

struct Kernel;

impl Cgroupfs for Kernel {
    fn read(&self, path: &Path) -> io::Result<String> {
        fs::read_to_string(path)
    }

    fn write(&self, path: &Path, value: &str) -> io::Result<()> {
        use std::io::Write;
        fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .write_all(value.as_bytes())
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn children(&self, path: &Path) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        Ok(names)
    }

    fn delegated(&self, path: &Path) -> bool {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // systemd sets both on a delegated cgroup; an unprivileged process
        // can read only the user one.
        [c"user.delegate", c"trusted.delegate"].iter().any(|name| {
            let mut value = [0u8; 8];
            // SAFETY: both names are NUL-terminated strings that outlive
            // the call, and the buffer's length is passed with it.
            let length = unsafe {
                libc::getxattr(
                    path.as_ptr(),
                    name.as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                )
            };
            usize::try_from(length).is_ok_and(|length| value[..length] == *b"1")
        })
    }

    fn alive(&self, pid: u32) -> bool {
        super::os_limits::process_exists(pid) != Some(false)
    }
}

/// Where this server's worker cgroups go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    base: PathBuf,
    layout: Layout,
    /// A unit of a systemd user manager without a delegation mark: that
    /// manager does not mark the units it delegates, so this one may not be.
    unmarked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// The server's own cgroup enables `memory` (the root cgroup).
    Own,
    /// The server is in `base/supervisor`; `moved` when it moved itself
    /// there, `enabled` when it enabled `memory` on `base`.
    Supervisor { moved: bool, enabled: bool },
}

impl Parent {
    fn describe(&self) -> String {
        let base = self.base.display();
        let layout = match self.layout {
            Layout::Own => format!("the server's cgroup {base} delegates memory"),
            Layout::Supervisor { moved, enabled } => format!(
                "server {} {base}/{SUPERVISOR}, memory {} on {base}",
                if moved { "moved into" } else { "in" },
                if enabled {
                    "enabled"
                } else {
                    "already enabled"
                },
            ),
        };
        if self.unmarked {
            format!(
                "{layout}; a user-manager unit without a delegation mark: without Delegate=memory systemd may turn the controller off later"
            )
        } else {
            layout
        }
    }
}

static PARENT: OnceLock<Result<Parent, String>> = OnceLock::new();

/// Decide where worker cgroups go and arrange it, once per process: later
/// calls return the first answer. Must run before the first worker starts,
/// which every worker start ensures by calling it first.
pub fn prepare() -> Result<&'static Parent, &'static str> {
    PARENT
        .get_or_init(|| {
            let own = fs::read_to_string("/proc/self/cgroup")
                .map_err(|error| format!("cgroup v2 unavailable: {error}"))?;
            prepare_in(&Kernel, Path::new(ROOT), &own, std::process::id())
        })
        .as_ref()
        .map_err(String::as_str)
}

fn memory_listed(text: &str) -> bool {
    text.split_whitespace().any(|name| name == "memory")
}

fn read_in(fs: &dyn Cgroupfs, path: &Path, name: &str) -> Result<String, String> {
    let file = path.join(name);
    fs.read(&file)
        .map_err(|error| format!("cgroup v2 unavailable: {}: {error}", file.display()))
}

/// The root cgroup has no `cgroup.type`.
fn is_root(fs: &dyn Cgroupfs, path: &Path) -> bool {
    fs.read(&path.join("cgroup.type"))
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Below a systemd user manager (`user@<uid>.service`).
fn in_user_manager(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative.components().any(|part| {
            part.as_os_str()
                .to_str()
                .is_some_and(|name| name.starts_with("user@") && name.ends_with(".service"))
        })
    })
}

fn systemd_unit(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            [".service", ".scope", ".slice"]
                .iter()
                .any(|end| name.ends_with(end))
        })
}

fn prepare_in(
    fs: &dyn Cgroupfs,
    root: &Path,
    proc_cgroup: &str,
    pid: u32,
) -> Result<Parent, String> {
    let relative = proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
        .filter(|relative| relative.starts_with('/') && !relative.ends_with(" (deleted)"))
        .ok_or_else(|| "cgroup v2 unavailable: no unified hierarchy".to_owned())?;
    let own = root.join(relative.trim_start_matches('/'));
    if memory_listed(&read_in(fs, &own, "cgroup.subtree_control")?) {
        remove_stale(fs, &own, pid);
        return Ok(Parent {
            base: own,
            layout: Layout::Own,
            unmarked: false,
        });
    }
    if is_root(fs, &own) {
        return Err(format!(
            "cgroup v2 memory controller not enabled in the root cgroup {}",
            own.display()
        ));
    }
    let in_leaf = own.file_name().is_some_and(|name| name == SUPERVISOR)
        && own.parent().is_some_and(|parent| !is_root(fs, parent));
    let base = match own.parent() {
        Some(parent) if in_leaf => parent.to_path_buf(),
        _ => own.clone(),
    };
    // systemd owns the cgroups below a unit it did not delegate and may
    // turn their controllers off. The system manager (251 and later) marks
    // the units it delegates; a user manager (255 at least) marks none, so
    // there the mark's absence says nothing.
    let unmarked = systemd_unit(&base) && !fs.delegated(&base);
    if unmarked && !in_user_manager(root, &base) {
        return Err(format!(
            "cgroup v2 memory controller not delegated to {}: a systemd unit without Delegate=memory",
            base.display()
        ));
    }
    if !memory_listed(&read_in(fs, &base, "cgroup.controllers")?) {
        return Err(format!(
            "cgroup v2 memory controller not delegated to {}",
            base.display()
        ));
    }
    let already = in_leaf && memory_listed(&read_in(fs, &base, "cgroup.subtree_control")?);
    if !already {
        let own_pid = pid.to_string();
        let others = read_in(fs, &base, "cgroup.procs")?
            .split_whitespace()
            .filter(|other| *other != own_pid)
            .count();
        if others > 0 {
            return Err(format!(
                "cgroup v2: {others} other process{} in {} keep its memory controller from being enabled for worker cgroups (run zword-mcp alone in a unit with Delegate=memory)",
                if others == 1 { "" } else { "es" },
                base.display()
            ));
        }
        let leaf = base.join(SUPERVISOR);
        if !in_leaf {
            let created = match fs.create_dir(&leaf) {
                Ok(()) => true,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
                Err(error) => {
                    return Err(format!(
                        "cgroup v2 not writable: {}: {error}",
                        leaf.display()
                    ));
                }
            };
            if let Err(error) = fs.write(&leaf.join("cgroup.procs"), &own_pid) {
                if created {
                    let _ = fs.remove_dir(&leaf);
                }
                return Err(format!(
                    "cgroup v2: moving the server into {}: {error}",
                    leaf.display()
                ));
            }
        }
        let control = base.join("cgroup.subtree_control");
        if let Err(error) = fs.write(&control, "+memory") {
            return Err(format!(
                "cgroup v2: enabling memory in {}: {error} (the server stays in {})",
                control.display(),
                leaf.display()
            ));
        }
        if !memory_listed(&read_in(fs, &base, "cgroup.subtree_control")?) {
            return Err(format!(
                "cgroup v2: memory not enabled in {} after writing +memory",
                control.display()
            ));
        }
    }
    remove_stale(fs, &base, pid);
    Ok(Parent {
        base,
        layout: Layout::Supervisor {
            moved: !in_leaf,
            enabled: !already,
        },
        unmarked,
    })
}

fn worker_name(server: u32, slot: usize, generation: u64) -> String {
    format!("{WORKER_PREFIX}{server}-{slot}-{generation}")
}

/// An empty sibling can belong to another service. Only consider the
/// exact spelling produced by create_in, including all three numbers.
fn worker_server(name: &str) -> Option<u32> {
    let mut fields = name.strip_prefix(WORKER_PREFIX)?.split('-');
    let server: u32 = fields.next()?.parse().ok()?;
    let slot = fields.next()?.parse().ok()?;
    let generation = fields.next()?.parse().ok()?;
    (server != 0 && name == worker_name(server, slot, generation)).then_some(server)
}

/// Remove the empty worker cgroups of servers that are gone (killed
/// before they could remove them). The kernel refuses to remove a cgroup
/// that holds a process.
fn remove_stale(fs: &dyn Cgroupfs, base: &Path, pid: u32) {
    let Ok(children) = fs.children(base) else {
        return;
    };
    for name in children {
        if let Some(server) = worker_server(&name)
            && server != pid
            && !fs.alive(server)
        {
            let _ = fs.remove_dir(&base.join(name));
        }
    }
}

/// The cgroup of one worker: made and limited before the worker starts,
/// entered by the worker's process before exec, removed when dropped.
pub struct Group {
    path: PathBuf,
    procs: CString,
    memory: u64,
    swap: bool,
    parent: &'static Parent,
}

impl Group {
    /// Make `zword-worker-<server>-<slot>-<generation>` for a worker about
    /// to start, with its limits.
    pub fn create(slot: usize, _generation: u64, memory: u64) -> Result<Self, String> {
        // dove patch: use a process-wide monotonic worker counter so multiple
        // embedded Pools in one process never collide on slot 0 / generation 1.
        static NEXT_WORKER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let unique_generation = NEXT_WORKER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let parent = prepare().map_err(str::to_owned)?;
        create_in(
            &Kernel,
            parent,
            std::process::id(),
            slot,
            unique_generation,
            memory,
        )
    }

    /// `cgroup.procs` of the group, for [`enter`].
    pub fn procs(&self) -> CString {
        self.procs.clone()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn describe(&self) -> String {
        format!(
            "cgroup v2 memory.max={} {} at {} ({})",
            self.memory,
            if self.swap {
                "memory.swap.max=0"
            } else {
                "memory.swap.max not set (no swap accounting)"
            },
            self.path.display(),
            self.parent.describe()
        )
    }

    /// Whether the kernel killed a process of this group for memory.
    pub fn oom_killed(&self) -> bool {
        fs::read_to_string(self.path.join("memory.events"))
            .ok()
            .and_then(|events| {
                events.lines().find_map(|line| {
                    line.strip_prefix("oom_kill ")
                        .and_then(|count| count.trim().parse::<u64>().ok())
                })
            })
            .is_some_and(|count| count > 0)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // Empty once the worker was reaped.
        let _ = fs::remove_dir(&self.path);
    }
}

fn create_in(
    fs: &dyn Cgroupfs,
    parent: &'static Parent,
    server: u32,
    slot: usize,
    generation: u64,
    memory: u64,
) -> Result<Group, String> {
    // Checked for each worker: a manager or an administrator may have
    // turned the controller off since.
    if !memory_listed(&read_in(fs, &parent.base, "cgroup.subtree_control")?) {
        return Err(format!(
            "cgroup v2 memory controller no longer enabled in {}",
            parent.base.display()
        ));
    }
    let path = parent.base.join(worker_name(server, slot, generation));
    let made = match fs.create_dir(&path) {
        // An empty leaf of an earlier server with the same process id.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            fs.remove_dir(&path).and_then(|()| fs.create_dir(&path))
        }
        other => other,
    };
    made.map_err(|error| format!("cgroup v2 not writable: {}: {error}", path.display()))?;
    let procs = CString::new(path.join("cgroup.procs").as_os_str().as_bytes())
        .map_err(|error| format!("cgroup v2 path: {error}"))?;
    let mut group = Group {
        path,
        procs,
        memory,
        swap: false,
        parent,
    };
    let write = |name: &str, value: &str| {
        fs.write(&group.path.join(name), value)
            .map_err(|error| format!("cgroup v2 {name}: {error}"))
    };
    write("memory.max", &memory.to_string())?;
    // Swap would turn the limit into slow thrashing; kernels without swap
    // accounting have no such file.
    group.swap = write("memory.swap.max", "0").is_ok();
    Ok(group)
}

/// Move the calling process into the cgroup whose `cgroup.procs` this is.
/// Runs in the forked child before exec, so it is async-signal-safe: it
/// calls getpid, open, write and close and allocates nothing.
pub fn enter(procs: &CStr) -> io::Result<()> {
    // SAFETY: getpid has no arguments and cannot fail.
    let pid = unsafe { libc::getpid() };
    let mut digits = [0u8; 20];
    let mut start = digits.len();
    let mut rest = u64::try_from(pid).unwrap_or(0);
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    // SAFETY: `procs` is a NUL-terminated path that outlives the call.
    let fd = unsafe { libc::open(procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let text = &digits[start..];
    // SAFETY: `fd` is open; the pointer and length name the live digits.
    let written = unsafe { libc::write(fd, text.as_ptr().cast(), text.len()) };
    let error = io::Error::last_os_error();
    // SAFETY: `fd` is open and closed once.
    unsafe { libc::close(fd) };
    if usize::try_from(written) != Ok(text.len()) {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashSet,
        sync::atomic::{AtomicU64, Ordering},
    };

    /// A cgroup v2 filesystem in a temporary directory that keeps the
    /// rules the decisions depend on: a non-root cgroup with processes
    /// cannot enable `memory` and one with `memory` enabled takes no
    /// process; a process is in one cgroup; a controller is available
    /// where the parent enables it; interface files are never created.
    struct Fake {
        root: PathBuf,
        delegated: HashSet<PathBuf>,
        refused: HashSet<PathBuf>,
        dead: HashSet<u32>,
    }

    impl Fake {
        fn new(root_control: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "zword-cgroup-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("cgroup.controllers"), "cpu memory pids").unwrap();
            fs::write(root.join("cgroup.subtree_control"), root_control).unwrap();
            fs::write(root.join("cgroup.procs"), "").unwrap();
            Self {
                root,
                delegated: HashSet::new(),
                refused: HashSet::new(),
                dead: HashSet::new(),
            }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.root.join(relative.trim_start_matches('/'))
        }

        /// Make the cgroups of a relative path, enabling `memory` on each
        /// ancestor.
        fn unit(&self, relative: &str) -> PathBuf {
            let mut path = self.root.clone();
            for part in relative.trim_matches('/').split('/') {
                if !memory_listed(&self.read(&path.join("cgroup.subtree_control")).unwrap()) {
                    self.write(&path.join("cgroup.subtree_control"), "+memory")
                        .unwrap();
                }
                path = path.join(part);
                self.create_dir(&path).unwrap();
            }
            path
        }

        fn procs(&self, path: &Path) -> Vec<String> {
            self.read(&path.join("cgroup.procs"))
                .unwrap()
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        }

        fn all_cgroups(&self) -> Vec<PathBuf> {
            let mut found = vec![self.root.clone()];
            let mut index = 0;
            while index < found.len() {
                for name in self.children(&found[index]).unwrap() {
                    let child = found[index].join(name);
                    found.push(child);
                }
                index += 1;
            }
            found
        }

        fn refuse(&mut self, path: PathBuf) {
            self.refused.insert(path);
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn errno(raw: i32) -> io::Error {
        io::Error::from_raw_os_error(raw)
    }

    impl Cgroupfs for Fake {
        fn read(&self, path: &Path) -> io::Result<String> {
            fs::read_to_string(path)
        }

        fn write(&self, path: &Path, value: &str) -> io::Result<()> {
            if self.refused.contains(path) {
                return Err(errno(libc::EACCES));
            }
            if !path.is_file() {
                return Err(errno(libc::ENOENT));
            }
            let dir = path.parent().unwrap();
            let is_root = dir == self.root;
            match path.file_name().and_then(|name| name.to_str()) {
                Some("cgroup.procs") => {
                    let control = self.read(&dir.join("cgroup.subtree_control"))?;
                    if !is_root && memory_listed(&control) {
                        return Err(errno(libc::EBUSY));
                    }
                    let pid = value.trim();
                    for cgroup in self.all_cgroups() {
                        let kept: Vec<String> = self
                            .procs(&cgroup)
                            .into_iter()
                            .filter(|other| other != pid)
                            .collect();
                        fs::write(cgroup.join("cgroup.procs"), kept.join("\n"))?;
                    }
                    let mut procs = self.procs(dir);
                    procs.push(pid.to_owned());
                    fs::write(path, procs.join("\n"))
                }
                Some("cgroup.subtree_control") => {
                    assert_eq!(value, "+memory");
                    if !memory_listed(&self.read(&dir.join("cgroup.controllers"))?) {
                        return Err(errno(libc::ENOENT));
                    }
                    if !is_root && !self.procs(dir).is_empty() {
                        return Err(errno(libc::EBUSY));
                    }
                    let mut control = self.read(path)?;
                    if !memory_listed(&control) {
                        control.push_str(" memory");
                    }
                    fs::write(path, control.trim())?;
                    for child in self.children(dir)? {
                        let child = dir.join(child);
                        fs::write(child.join("cgroup.controllers"), "memory")?;
                        fs::write(child.join("memory.max"), "max")?;
                    }
                    Ok(())
                }
                _ => fs::write(path, value),
            }
        }

        fn create_dir(&self, path: &Path) -> io::Result<()> {
            if self.refused.contains(path) {
                return Err(errno(libc::EACCES));
            }
            fs::create_dir(path)?;
            let parent = path.parent().unwrap();
            let available = self.read(&parent.join("cgroup.subtree_control"))?;
            fs::write(path.join("cgroup.type"), "domain")?;
            fs::write(path.join("cgroup.controllers"), &available)?;
            fs::write(path.join("cgroup.subtree_control"), "")?;
            fs::write(path.join("cgroup.procs"), "")?;
            if memory_listed(&available) {
                fs::write(path.join("memory.max"), "max")?;
                fs::write(path.join("memory.swap.max"), "max")?;
                fs::write(path.join("memory.events"), "oom 0\noom_kill 0\n")?;
            }
            Ok(())
        }

        fn remove_dir(&self, path: &Path) -> io::Result<()> {
            if !self.procs(path).is_empty() || !self.children(path)?.is_empty() {
                return Err(errno(libc::EBUSY));
            }
            fs::remove_dir_all(path)
        }

        fn children(&self, path: &Path) -> io::Result<Vec<String>> {
            Kernel.children(path)
        }

        fn delegated(&self, path: &Path) -> bool {
            self.delegated.contains(path)
        }

        fn alive(&self, pid: u32) -> bool {
            !self.dead.contains(&pid)
        }
    }

    const SCOPE: &str = "system.slice/zword.scope";

    /// A delegated scope with the server (pid 100) in it, as
    /// `systemd-run --scope -p Delegate=memory` leaves it.
    fn delegated_scope() -> (Fake, PathBuf) {
        let mut fake = Fake::new("cpu memory pids");
        let base = fake.unit(SCOPE);
        fake.delegated.insert(base.clone());
        fake.write(&base.join("cgroup.procs"), "100").unwrap();
        (fake, base)
    }

    fn leak(parent: Parent) -> &'static Parent {
        Box::leak(Box::new(parent))
    }

    #[test]
    fn a_delegated_scope_moves_the_server_into_a_supervisor_leaf() {
        let (fake, base) = delegated_scope();
        let parent = prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap();
        assert_eq!(parent.base, base);
        assert_eq!(
            parent.layout,
            Layout::Supervisor {
                moved: true,
                enabled: true
            }
        );
        assert!(fake.procs(&base).is_empty());
        assert_eq!(fake.procs(&base.join(SUPERVISOR)), ["100"]);
        assert!(memory_listed(
            &fake.read(&base.join("cgroup.subtree_control")).unwrap()
        ));
        assert!(parent.describe().contains("moved into"));

        // A worker's leaf is a sibling of the supervisor, limited before
        // the worker starts; the forked child (in the supervisor leaf)
        // enters it, and `base` never holds a worker.
        let parent = leak(parent);
        let group = create_in(&fake, parent, 100, 0, 1, 1 << 30).unwrap();
        assert_eq!(group.path, base.join("zword-worker-100-0-1"));
        assert_eq!(
            group.procs.to_bytes(),
            base.join("zword-worker-100-0-1/cgroup.procs")
                .as_os_str()
                .as_bytes()
        );
        assert_eq!(
            fake.read(&group.path.join("memory.max")).unwrap(),
            "1073741824"
        );
        assert_eq!(fake.read(&group.path.join("memory.swap.max")).unwrap(), "0");
        fake.write(&base.join(SUPERVISOR).join("cgroup.procs"), "101")
            .unwrap();
        fake.write(&group.path.join("cgroup.procs"), "101").unwrap();
        assert!(fake.procs(&base).is_empty());
        assert_eq!(fake.procs(&group.path), ["101"]);
        assert!(
            group
                .describe()
                .contains("memory.max=1073741824 memory.swap.max=0")
        );

        // The kernel's rule holds for the worker's leaf too: a second
        // worker gets its own sibling.
        let second = create_in(&fake, parent, 100, 1, 1, 1 << 30).unwrap();
        assert_eq!(second.path, base.join("zword-worker-100-1-1"));
    }

    #[test]
    fn a_server_started_again_in_its_supervisor_leaf_reuses_the_layout() {
        let (fake, base) = delegated_scope();
        prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap();
        // The first server exec'd a new one in place (same leaf).
        fake.write(&base.join(SUPERVISOR).join("cgroup.procs"), "200")
            .unwrap();
        let parent = prepare_in(
            &fake,
            &fake.root,
            "0::/system.slice/zword.scope/supervisor\n",
            200,
        )
        .unwrap();
        assert_eq!(parent.base, base);
        assert_eq!(
            parent.layout,
            Layout::Supervisor {
                moved: false,
                enabled: false
            }
        );
        assert!(parent.describe().contains("already enabled"));
    }

    #[test]
    fn an_existing_supervisor_leaf_is_reused_when_the_server_is_in_base() {
        let (fake, base) = delegated_scope();
        fake.create_dir(&base.join(SUPERVISOR)).unwrap();
        let parent = prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap();
        assert_eq!(
            parent.layout,
            Layout::Supervisor {
                moved: true,
                enabled: true
            }
        );
        assert_eq!(fake.procs(&base.join(SUPERVISOR)), ["100"]);
    }

    #[test]
    fn a_supervisor_leaf_whose_parent_lacks_memory_enables_it() {
        let (fake, base) = delegated_scope();
        fake.create_dir(&base.join(SUPERVISOR)).unwrap();
        fake.write(&base.join(SUPERVISOR).join("cgroup.procs"), "100")
            .unwrap();
        let parent = prepare_in(
            &fake,
            &fake.root,
            "0::/system.slice/zword.scope/supervisor\n",
            100,
        )
        .unwrap();
        assert_eq!(
            parent.layout,
            Layout::Supervisor {
                moved: false,
                enabled: true
            }
        );
    }

    #[test]
    fn the_root_cgroup_with_memory_keeps_leaves_below_it() {
        let fake = Fake::new("cpu memory pids");
        fake.write(&fake.root.join("cgroup.procs"), "100").unwrap();
        let parent = prepare_in(&fake, &fake.root, "0::/\n", 100).unwrap();
        assert_eq!(parent.base, fake.root);
        assert_eq!(parent.layout, Layout::Own);
        assert!(!fake.root.join(SUPERVISOR).exists());
        let group = create_in(&fake, leak(parent), 100, 0, 1, 4096).unwrap();
        assert_eq!(group.path, fake.root.join("zword-worker-100-0-1"));
        assert_eq!(fake.procs(&fake.root), ["100"]);
    }

    #[test]
    fn the_root_cgroup_without_memory_is_left_alone() {
        let fake = Fake::new("cpu pids");
        let refused = prepare_in(&fake, &fake.root, "0::/\n", 100).unwrap_err();
        assert!(
            refused.contains("not enabled in the root cgroup"),
            "{refused}"
        );
        assert!(!fake.root.join(SUPERVISOR).exists());
    }

    #[test]
    fn a_systemd_unit_without_delegation_is_not_restructured() {
        let fake = Fake::new("cpu memory pids");
        let base = fake.unit(SCOPE);
        fake.write(&base.join("cgroup.procs"), "100").unwrap();
        let refused =
            prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap_err();
        assert!(refused.contains("without Delegate=memory"), "{refused}");
        assert_eq!(fake.procs(&base), ["100"]);
        assert!(!base.join(SUPERVISOR).exists());
    }

    #[test]
    fn a_user_manager_unit_without_a_mark_is_used_and_says_so() {
        // `systemd-run --user --scope -p Delegate=memory`: systemd 255's
        // user manager sets no delegation attribute.
        let fake = Fake::new("cpu memory pids");
        let relative = "user.slice/user-1000.slice/user@1000.service/app.slice/zword.scope";
        let base = fake.unit(relative);
        fake.write(&base.join("cgroup.procs"), "100").unwrap();
        let parent = prepare_in(&fake, &fake.root, &format!("0::/{relative}\n"), 100).unwrap();
        assert_eq!(parent.base, base);
        assert!(parent.unmarked);
        assert!(parent.describe().contains("without a delegation mark"));
        assert_eq!(fake.procs(&base.join(SUPERVISOR)), ["100"]);
        assert!(!in_user_manager(&fake.root, &fake.path(SCOPE)));
    }

    #[test]
    fn other_processes_in_base_keep_the_server_in_place() {
        let (fake, base) = delegated_scope();
        fake.write(&base.join("cgroup.procs"), "300").unwrap();
        let refused =
            prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap_err();
        assert!(refused.contains("1 other process in"), "{refused}");
        assert_eq!(fake.procs(&base), ["100", "300"]);
        assert!(!base.join(SUPERVISOR).exists());
        // Processes outside the server's pid namespace read as 0.
        let (fake, base) = delegated_scope();
        fs::write(base.join("cgroup.procs"), "0\n0\n100").unwrap();
        let refused =
            prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap_err();
        assert!(refused.contains("2 other processes"), "{refused}");
    }

    #[test]
    fn memory_not_available_in_base_is_reported() {
        let fake = Fake::new("cpu memory pids");
        let base = fake.path("custom/zword");
        fake.create_dir(&fake.path("custom")).unwrap();
        // `custom` does not enable memory for its children.
        fake.create_dir(&base).unwrap();
        fake.write(&base.join("cgroup.procs"), "100").unwrap();
        let refused = prepare_in(&fake, &fake.root, "0::/custom/zword\n", 100).unwrap_err();
        assert!(refused.contains("not delegated to"), "{refused}");
        assert!(!base.join(SUPERVISOR).exists());
    }

    #[test]
    fn a_cgroup_without_write_access_is_reported() {
        let (mut fake, base) = delegated_scope();
        fake.refuse(base.join(SUPERVISOR));
        let refused =
            prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap_err();
        assert!(refused.contains("not writable"), "{refused}");
        assert_eq!(fake.procs(&base), ["100"]);

        // The move refused: the leaf made for it is removed again.
        let (mut fake, base) = delegated_scope();
        fake.refuse(base.join(SUPERVISOR).join("cgroup.procs"));
        let refused =
            prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap_err();
        assert!(refused.contains("moving the server"), "{refused}");
        assert!(!base.join(SUPERVISOR).exists());
        assert_eq!(fake.procs(&base), ["100"]);
    }

    #[test]
    fn a_refused_enable_leaves_the_server_in_its_leaf_and_reports_it() {
        let (mut fake, base) = delegated_scope();
        fake.refuse(base.join("cgroup.subtree_control"));
        let refused =
            prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap_err();
        assert!(refused.contains("enabling memory"), "{refused}");
        assert!(refused.contains("stays in"), "{refused}");
        assert_eq!(fake.procs(&base.join(SUPERVISOR)), ["100"]);
    }

    #[test]
    fn no_unified_hierarchy_is_reported() {
        let fake = Fake::new("memory");
        for text in ["11:memory:/user.slice\n", "0::/gone (deleted)\n", ""] {
            let refused = prepare_in(&fake, &fake.root, text, 100).unwrap_err();
            assert!(refused.contains("no unified hierarchy"), "{refused}");
        }
    }

    #[test]
    fn stale_cleanup_leaves_other_empty_groups_with_the_same_pid_prefix() {
        let (mut fake, base) = delegated_scope();
        fake.dead.insert(555);
        let unrelated = [
            "zword-worker-555",
            "zword-worker-555-archive",
            "zword-worker-555-1",
            "zword-worker-555-1-2-extra",
            "zword-worker-555-1-2.scope",
            "zword-worker-555-0-18446744073709551616",
            "zword-worker-0555-0-1",
            "zword-worker-555-+1-1",
            "zword-worker-555-0-01",
        ];
        for name in unrelated {
            fake.create_dir(&base.join(name)).unwrap();
        }
        let stale = base.join("zword-worker-555-1-2");
        fake.create_dir(&stale).unwrap();
        remove_stale(&fake, &base, 100);
        assert!(!stale.exists());
        for name in unrelated {
            assert!(base.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn worker_leaves_check_the_controller_and_replace_stale_ones() {
        let (mut fake, base) = delegated_scope();
        // Leaves of a killed server (555), of a live one (556), and one of
        // this server's names left by an earlier server with its pid.
        fake.dead.insert(555);
        let parent = prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap();
        for name in [
            "zword-worker-555-0-1",
            "zword-worker-556-0-1",
            "zword-worker-100-0-1",
        ] {
            fake.create_dir(&base.join(name)).unwrap();
        }
        let parent = prepare_in(
            &fake,
            &fake.root,
            "0::/system.slice/zword.scope/supervisor\n",
            100,
        )
        .map(|again| {
            assert_eq!(again.base, parent.base);
            again
        })
        .unwrap();
        assert!(!base.join("zword-worker-555-0-1").exists());
        assert!(base.join("zword-worker-556-0-1").exists());
        let parent = leak(parent);
        let group = create_in(&fake, parent, 100, 0, 1, 8192).unwrap();
        assert_eq!(fake.read(&group.path.join("memory.max")).unwrap(), "8192");

        // A controller turned off since: no leaf, the reason reported.
        fs::write(base.join("cgroup.subtree_control"), "pids").unwrap();
        let refused = create_in(&fake, parent, 100, 2, 1, 8192).err().unwrap();
        assert!(refused.contains("no longer enabled"), "{refused}");
        assert!(!base.join("zword-worker-100-2-1").exists());
    }

    #[test]
    fn kernels_without_swap_accounting_still_get_memory_max() {
        let (fake, base) = delegated_scope();
        let parent =
            leak(prepare_in(&fake, &fake.root, "0::/system.slice/zword.scope\n", 100).unwrap());
        // As without CONFIG_MEMCG_SWAP: the write finds no file.
        let mut fake = fake;
        fake.refuse(base.join("zword-worker-100-0-1/memory.swap.max"));
        let group = create_in(&fake, parent, 100, 0, 1, 8192).unwrap();
        assert!(!group.swap);
        assert!(group.describe().contains("memory.swap.max not set"));
    }
}
