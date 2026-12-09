//! What survives dove closing unexpectedly: the servers its agents started
//! are written to `agent-servers.json` in dove's folder as they start (and
//! again as they say their port or start more processes), and taken out as
//! they stop. A dove that quits stops them; one that crashed leaves them
//! running with nobody to stop them. The next dove reads the file: a
//! server whose dove is gone and one of whose processes is still the one
//! it started (same pid, start time and command line) is left from before,
//! and listed to stop ([`survivors`]). Nothing is stopped by itself.
//!
//! Doves of one folder share the file: each writes its own servers and
//! keeps the others' while their dove runs.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use dove_os::process::Identity;
use serde::{Deserialize, Serialize};

/// One process of a server, as it was when written down.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub pid: u32,
    /// When it started, as the system says it ([`Identity::started`]).
    pub started: String,
    pub command: String,
}

impl Member {
    /// Process `pid` as it is now; `None` when it is gone.
    pub fn of(pid: u32, identity: &dyn Fn(u32) -> Option<Identity>) -> Option<Self> {
        identity(pid).map(|found| Member { pid, started: found.started, command: found.command })
    }

    /// Whether it still runs: its pid is still the process it was.
    pub fn alive(&self, identity: &dyn Fn(u32) -> Option<Identity>) -> bool {
        identity(self.pid).is_some_and(|now| now.started == self.started && now.command == self.command)
    }
}

/// A server an agent started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    /// The dove that started it, or took it over from one that closed.
    pub dove: Member,
    /// The name its agent gave it (`viz`).
    pub name: String,
    pub command: String,
    /// The project (its name) whose task started it.
    pub project: String,
    /// The agent that started it: `Lead`, or a worker's name.
    pub agent: String,
    pub port: Option<u16>,
    /// Its processes when last written: the shell and what it started.
    pub members: Vec<Member>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    servers: Vec<Server>,
}

/// Where the record is kept.
pub fn path() -> PathBuf {
    crate::settings::config_dir().join("agent-servers.json")
}

/// What the file at `path` lists; nothing when it is missing or unreadable.
pub fn load(path: &Path) -> Vec<Server> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<File>(&text).ok())
        .map(|file| file.servers)
        .unwrap_or_default()
}

/// Write `ours` (this dove's, `me`) to `path`, keeping what other doves
/// wrote there while their dove or any of the server's processes still
/// runs: a crashed dove's servers wait for the next dove to start. One
/// `ours` took over ([`survivors`]) is written once, as ours.
pub fn save(path: &Path, me: &Member, ours: &[Server], identity: &dyn Fn(u32) -> Option<Identity>) -> std::io::Result<()> {
    let taken: Vec<&Member> = ours.iter().flat_map(|server| &server.members).collect();
    let others = load(path).into_iter().filter(|server| {
        server.dove != *me
            && !server.members.iter().any(|member| taken.contains(&member))
            && (server.dove.alive(identity) || server.members.iter().any(|member| member.alive(identity)))
    });
    let mut servers: Vec<Server> = others.collect();
    servers.extend(ours.iter().cloned());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&File { servers }).map_err(std::io::Error::other)?;
    // A partial file of this write alone: two writes (of this dove or of
    // two doves of one folder) each rename their own over the record.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let partial = path.with_extension(format!("json.{}-{}.partial", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })
}

/// The servers in `recorded` left from a dove that is gone, with only
/// those of their processes that still run as they were; taken over by
/// `me`.
pub fn survivors(recorded: Vec<Server>, me: &Member, identity: &dyn Fn(u32) -> Option<Identity>) -> Vec<Server> {
    recorded
        .into_iter()
        .filter(|server| server.dove != *me && !server.dove.alive(identity))
        .filter_map(|mut server| {
            server.members.retain(|member| member.alive(identity));
            server.dove = me.clone();
            (!server.members.is_empty()).then_some(server)
        })
        .collect()
}

/// Stop what still runs of `server`: each of its processes that is still
/// the one it was, with what it started.
pub fn stop(server: &Server, identity: &dyn Fn(u32) -> Option<Identity>) {
    for member in server.members.iter().filter(|member| member.alive(identity)) {
        dove_os::process::kill_tree(member.pid);
    }
}

// Both tests drive real Unix processes (`sleep`, `ps`).
#[cfg(all(test, unix))]
mod tests {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    use super::*;

    fn identity(pid: u32) -> Option<Identity> {
        dove_os::process::identity(pid)
    }

    fn server(dove: Member, members: Vec<Member>) -> Server {
        Server {
            dove,
            name: "tilefx".into(),
            command: "python3 -m http.server 8765".into(),
            project: "tile-viewer".into(),
            agent: "Lead".into(),
            port: Some(8765),
            members,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-servers-record-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("agent-servers.json")
    }

    /// A dove that crashed left a server running: the next dove finds it
    /// by its pid, start time and command line, lists it, and stops it on
    /// the user's word. One whose pid is another program's now is not it.
    #[test]
    fn a_server_a_crashed_dove_left_is_found_again_and_stopped() {
        let path = scratch("crash");
        // The dove that crashed: a process that has ended.
        let mut gone = Command::new("sleep").arg("30").spawn().unwrap();
        let crashed = Member::of(gone.id(), &identity).unwrap();
        gone.kill().unwrap();
        gone.wait().unwrap();
        // The server it started, still running.
        let mut child = Command::new("sleep").arg("60").stdout(Stdio::null()).spawn().unwrap();
        let live = Member::of(child.id(), &identity).unwrap();
        let reused = Member { started: "Thu Jan  1 00:00:00 1970".into(), ..live.clone() };
        let me = Member::of(std::process::id(), &identity).unwrap();

        save(&path, &crashed, &[server(crashed.clone(), vec![live.clone(), reused])], &identity).unwrap();
        let recorded = load(&path);
        assert_eq!(recorded.len(), 1, "written as it started");

        let left = survivors(recorded, &me, &identity);
        assert_eq!(
            left,
            [Server { dove: me.clone(), ..server(crashed, vec![live.clone()]) }],
            "only the process that is still the one it was"
        );
        save(&path, &me, &left, &identity).unwrap();
        assert_eq!(load(&path), left, "kept listed until stopped, in case this dove closes too");

        stop(&left[0], &identity);
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(child.try_wait().unwrap().is_some(), "stopped");
        save(&path, &me, &[], &identity).unwrap();
        assert!(load(&path).is_empty(), "taken out once stopped");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A dove still running keeps its servers: another dove of the same
    /// folder neither takes them over nor drops them from the file.
    #[test]
    fn another_running_doves_servers_are_kept_and_not_taken_over() {
        let path = scratch("other");
        let mut other_dove = Command::new("sleep").arg("30").spawn().unwrap();
        let other = Member::of(other_dove.id(), &identity).unwrap();
        let me = Member::of(std::process::id(), &identity).unwrap();
        let theirs = server(other.clone(), vec![other.clone()]);
        save(&path, &other, std::slice::from_ref(&theirs), &identity).unwrap();
        assert!(survivors(load(&path), &me, &identity).is_empty(), "its dove runs");
        let mine = server(me.clone(), vec![me.clone()]);
        save(&path, &me, std::slice::from_ref(&mine), &identity).unwrap();
        assert_eq!(load(&path), [theirs, mine]);
        other_dove.kill().unwrap();
        other_dove.wait().unwrap();
        save(&path, &me, &[], &identity).unwrap();
        assert!(load(&path).is_empty(), "a gone dove's entry goes once nothing of it runs");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Writes at the same time never take each other's partial file: each
    /// one lands, and the record is one of them whole.
    #[test]
    fn writes_at_the_same_time_all_land() {
        let path = scratch("same-time");
        let me = Member::of(std::process::id(), &identity).unwrap();
        let mine = server(me.clone(), vec![me.clone()]);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..50 {
                        save(&path, &me, std::slice::from_ref(&mine), &identity).unwrap();
                    }
                });
            }
        });
        assert_eq!(load(&path), [mine]);
        let dir = path.parent().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1, "no partial file left");
        let _ = std::fs::remove_dir_all(dir);
    }
}
