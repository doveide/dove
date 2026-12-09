//! Teammates' agents on this process's Flock bus, as `@<handle>/<name>`,
//! with mail carried over the Live Share session.
//!
//! Every agent a teammate's dove publishes gets a proxy seat on the bus, a
//! root of the bridge's own run: local agents `message`, `ask_agent` and
//! `answer` it like any agent, and what is posted to it leaves as [`Mail`]
//! over the [`Link`]. Mail from a teammate is posted here by the proxy of
//! the agent that sent it. Message ids are each dove's own: a question's
//! answer names the id on the asking dove (kept per message received).

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use dove_agent_model::MessageKind;

use super::{
    state::{Person, Team},
    wire::{AgentInfo, Mail, MailKind, TeamPayload},
};
use crate::{
    subagent::bus::{Hub, Member, Outgoing, Relay, Remote, Sent},
    tools::util::canonical_key,
};

/// How this dove's payloads reach teammates' doves.
pub trait Link: Send + Sync {
    /// Send `payload` to one person (by [`Person::id`]) or, with `None`,
    /// everyone. Must not block: the bus calls it holding its lock.
    fn send(&self, to: Option<&str>, payload: TeamPayload);
}

/// Received ids remembered for replies, per bridge.
const REPLIES_KEPT: usize = 4096;

/// Teammates' agents on the bus for one shared repository, while the
/// session lasts; dropping it (or [`Bridge::stop`]) takes them off.
pub struct Bridge {
    shared: Arc<Shared>,
    publisher: Option<JoinHandle<()>>,
}

struct Shared {
    hub: Arc<Hub>,
    team: Arc<Team>,
    link: Arc<dyn Link>,
    /// The bus run holding the proxies.
    run: u64,
    /// By person id.
    proxies: Mutex<HashMap<String, Vec<Proxy>>>,
    /// The agents each person's dove last sent, by person id: a payload may
    /// come before its sender's join, which then applies it.
    agents: Mutex<HashMap<String, Vec<AgentInfo>>>,
    /// A received message's id here → (who sent it, its id on their dove).
    replies: Arc<Mutex<BTreeMap<i64, (String, i64)>>>,
    pings: Mutex<HashMap<u64, Ping>>,
    ponged: Condvar,
    nonce: AtomicU64,
    stop: AtomicBool,
}

struct Proxy {
    /// The agent's name on its own dove.
    agent: String,
    handle: String,
    member: Arc<Member>,
}

struct Ping {
    person: Person,
    sent: Instant,
    rtt: Option<Duration>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Bridge {
    /// Put `team`'s teammates' agents on the process's bus, carrying mail
    /// over `link`, and publish this dove's agents to them whenever they
    /// change.
    ///
    /// The proxies' run uses the local runs' message store (the sessions
    /// database), found on the bus: a local run's, or the first one to
    /// start after this.
    pub fn start(team: Arc<Team>, link: Arc<dyn Link>) -> Bridge {
        Bridge::on(Hub::global(), team, link)
    }

    /// [`Bridge::start`] on `hub`.
    pub(crate) fn on(hub: Arc<Hub>, team: Arc<Team>, link: Arc<dyn Link>) -> Bridge {
        let run = hub.open_team();
        let shared = Arc::new(Shared {
            hub,
            team,
            link,
            run,
            proxies: Mutex::new(HashMap::new()),
            agents: Mutex::new(HashMap::new()),
            replies: Arc::new(Mutex::new(BTreeMap::new())),
            pings: Mutex::new(HashMap::new()),
            ponged: Condvar::new(),
            nonce: AtomicU64::new(1),
            stop: AtomicBool::new(false),
        });
        for teammate in shared.team.teammates() {
            shared.sync(&teammate.person.id);
        }
        let publisher = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("live-share-agents".into())
                .spawn(move || shared.publish())
                .map_err(|error| log::warn!("live share: can't start publishing agents: {error}"))
                .ok()
        };
        Bridge { shared, publisher }
    }

    /// A payload from `from` (a [`Person::id`]). [`TeamPayload::Work`] is
    /// the caller's (`Team::set_work`).
    pub fn receive(&self, from: &str, payload: TeamPayload) {
        let shared = &self.shared;
        match payload {
            TeamPayload::Agents { agents } => {
                lock(&shared.agents).insert(from.to_owned(), agents.clone());
                shared.team.set_agents(from, agents);
                shared.sync(from);
            }
            TeamPayload::Mail(mail) => shared.mail(from, mail),
            TeamPayload::Ping { nonce } => shared.link.send(Some(from), TeamPayload::Pong { nonce }),
            TeamPayload::Pong { nonce } => {
                if let Some(ping) = lock(&shared.pings).get_mut(&nonce).filter(|ping| ping.person.id == from) {
                    ping.rtt.get_or_insert_with(|| ping.sent.elapsed());
                }
                shared.ponged.notify_all();
            }
            TeamPayload::Work(_) => {}
        }
    }

    /// Someone joined the session (or their name changed): they're on the
    /// team, get this dove's agents, and local leads hear of it.
    pub fn person_joined(&self, person: &Person) {
        let shared = &self.shared;
        let known = shared.team.teammates().iter().any(|teammate| teammate.person.id == person.id);
        shared.team.upsert_person(person.clone());
        // Agents they sent before joining.
        if let Some(agents) = lock(&shared.agents).get(&person.id).cloned() {
            shared.team.set_agents(&person.id, agents);
        }
        shared.sync(&person.id);
        if !known {
            shared.hub.notice(&format!(
                "{} joined. Their agents are @{handle}/<name>, @{handle} is their lead; `agents` lists them.",
                person.name,
                handle = person.handle
            ));
        }
        shared.link.send(Some(&person.id), TeamPayload::Agents { agents: shared.local_agents() });
    }

    /// Someone left: their agents go, and local leads hear of it.
    pub fn person_left(&self, id: &str) {
        let shared = &self.shared;
        let person = shared.team.teammates().into_iter().find(|teammate| teammate.person.id == id).map(|teammate| teammate.person);
        // Off the team and the bus at once: `sync` reads the team under this
        // lock, so their agents arriving meanwhile can't bring them back.
        let gone = {
            let mut proxies = lock(&shared.proxies);
            shared.team.remove_person(id);
            proxies.remove(id)
        };
        drop(gone);
        lock(&shared.agents).remove(id);
        if let Some(person) = person {
            shared.hub.notice(&format!("{} left; their agents (@{}/…) are gone.", person.name, person.handle));
        }
    }

    /// This dove's live agents as teammates see them; files relative to
    /// the repository (others left out).
    pub fn local_agents(&self) -> Vec<AgentInfo> {
        self.shared.local_agents()
    }

    /// A line in local leads' next briefing. It wakes nobody.
    pub fn notice(&self, text: &str) {
        self.shared.hub.notice(text);
    }

    /// A round trip to each teammate's bridge, waiting up to `timeout`:
    /// its time, `None` for those that didn't answer. Blocking.
    pub fn check(&self, timeout: Duration) -> Vec<(Person, Option<Duration>)> {
        let shared = &self.shared;
        let nonces: Vec<u64> = shared
            .team
            .teammates()
            .into_iter()
            .map(|teammate| {
                let nonce = shared.nonce.fetch_add(1, Ordering::Relaxed);
                let id = teammate.person.id.clone();
                lock(&shared.pings).insert(nonce, Ping { person: teammate.person, sent: Instant::now(), rtt: None });
                shared.link.send(Some(&id), TeamPayload::Ping { nonce });
                nonce
            })
            .collect();
        let deadline = Instant::now() + timeout;
        let mut pings = lock(&shared.pings);
        while !nonces.iter().all(|nonce| pings.get(nonce).is_some_and(|ping| ping.rtt.is_some())) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            pings = shared.ponged.wait_timeout(pings, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
        nonces.iter().filter_map(|nonce| pings.remove(nonce)).map(|ping| (ping.person, ping.rtt)).collect()
    }

    /// Teammates' agents leave the bus.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let shared = &self.shared;
        shared.stop.store(true, Ordering::SeqCst);
        shared.hub.wake_waits();
        if let Some(publisher) = self.publisher.take() {
            let _ = publisher.join();
        }
        let proxies = std::mem::take(&mut *lock(&shared.proxies));
        drop(proxies);
        shared.hub.close_team(shared.run);
    }
}

impl Shared {
    /// Send this dove's agents to everyone whenever they change, until
    /// stopped.
    fn publish(&self) {
        let mut seen = self.hub.roster_version();
        let mut last: Option<Vec<AgentInfo>> = None;
        loop {
            let agents = self.local_agents();
            if last.as_ref() != Some(&agents) {
                self.link.send(None, TeamPayload::Agents { agents: agents.clone() });
                last = Some(agents);
            }
            match self.hub.wait_roster(seen, &self.stop) {
                Some(version) => seen = version,
                None => return,
            }
        }
    }

    fn local_agents(&self) -> Vec<AgentInfo> {
        let root = self.team.root();
        let mut agents = self.hub.local_agents();
        for agent in &mut agents {
            agent.files = agent.files.iter().filter_map(|file| relative(root, file)).collect();
        }
        agents
    }

    /// `id`'s proxies match the agents their dove last published.
    fn sync(&self, id: &str) {
        // The team is read under the lock: a sync that read it earlier can't
        // undo a later one, nor bring back someone who left.
        let mut proxies = lock(&self.proxies);
        let Some(teammate) = self.team.teammates().into_iter().find(|teammate| teammate.person.id == id) else {
            let gone = proxies.remove(id);
            drop(proxies);
            drop(gone);
            return;
        };
        let person = &teammate.person;
        let mut old = proxies.remove(id).unwrap_or_default();
        // A new handle renames them all.
        old.retain(|proxy| proxy.handle == person.handle);
        let mut kept = Vec::new();
        for agent in &teammate.agents {
            let remote = remote(person, agent);
            match old.iter().position(|proxy| proxy.agent == agent.name) {
                Some(at) => {
                    let proxy = old.swap_remove(at);
                    proxy.member.set_remote(remote);
                    kept.push(proxy);
                }
                None => kept.push(self.join(person, &agent.name, remote)),
            }
        }
        proxies.insert(id.to_owned(), kept);
        drop(proxies);
        // The rest leave.
        drop(old);
    }

    /// A proxy for `agent` of `person`.
    fn join(&self, person: &Person, agent: &str, remote: Remote) -> Proxy {
        let relay = self.relay(&person.id, agent);
        let member = self.hub.join_proxy(self.run, &format!("{}/{agent}", person.handle), remote, relay);
        Proxy { agent: agent.to_owned(), handle: person.handle.clone(), member }
    }

    /// Mail posted to the proxy of `agent` of person `id`, onto the link.
    fn relay(&self, id: &str, agent: &str) -> Relay {
        let (link, replies, id, agent) = (self.link.clone(), self.replies.clone(), id.to_owned(), agent.to_owned());
        Arc::new(move |out: Outgoing<'_>| {
            let kind = match out.kind {
                MessageKind::Question => MailKind::Question,
                MessageKind::Answer => MailKind::Answer,
                MessageKind::Message | MessageKind::Handoff | MessageKind::Result => MailKind::Message,
            };
            // A reply names what it answers by the id on their dove.
            let reply_to =
                out.reply_to.and_then(|local| lock(&replies).get(&local).filter(|(person, _)| *person == id).map(|(_, theirs)| *theirs));
            let mail = Mail { id: out.id, from: out.from.to_owned(), to: agent.clone(), kind, body: out.body.to_owned(), reply_to };
            link.send(Some(&id), TeamPayload::Mail(mail));
        })
    }

    /// The proxy of `agent` of person `id`; one is made when mail comes
    /// before their agents do.
    fn proxy(&self, id: &str, agent: &str) -> Option<Arc<Member>> {
        let mut proxies = lock(&self.proxies);
        if let Some(proxy) = proxies.get(id).and_then(|list| list.iter().find(|proxy| proxy.agent == agent)) {
            return Some(proxy.member.clone());
        }
        let person = self.team.teammates().into_iter().find(|teammate| teammate.person.id == id)?.person;
        let info = AgentInfo {
            name: agent.to_owned(),
            role: "agent".into(),
            lead: false,
            status: "unknown".into(),
            task: None,
            activity: None,
            files: Vec::new(),
        };
        let proxy = self.join(&person, agent, remote(&person, &info));
        let member = proxy.member.clone();
        proxies.entry(id.to_owned()).or_default().push(proxy);
        Some(member)
    }

    /// Mail from person `from`'s agent, posted here by its proxy.
    fn mail(&self, from: &str, mail: Mail) {
        let Some(proxy) = self.proxy(from, &mail.from) else {
            log::warn!("live share: mail from someone not in the session ({from}) dropped");
            return;
        };
        // Kept before the bus lets go of the message, so a reply to it,
        // however quick, names its id on their dove.
        let remember = |sent: &Sent| {
            let mut replies = lock(&self.replies);
            replies.insert(sent.id, (from.to_owned(), mail.id));
            while replies.len() > REPLIES_KEPT {
                replies.pop_first();
            }
        };
        let delivered = match (mail.kind, mail.reply_to) {
            (MailKind::Answer, Some(question)) => proxy
                .remote_answer(question, &mail.body, remember)
                .or_else(|_| proxy.deliver(&mail.to, MessageKind::Message, &mail.body, Some(question), remember)),
            (MailKind::Question, _) => proxy.deliver(&mail.to, MessageKind::Question, &mail.body, None, remember),
            (MailKind::Answer | MailKind::Message, reply_to) => {
                proxy.deliver(&mail.to, MessageKind::Message, &mail.body, reply_to, remember)
            }
        };
        if let Err(error) = delivered {
            log::warn!("live share: mail from {from}'s @{} for @{} not delivered: {error}", mail.from, mail.to);
        }
    }
}

fn remote(person: &Person, agent: &AgentInfo) -> Remote {
    Remote {
        owner: person.name.clone(),
        handle: person.handle.clone(),
        role: agent.role.clone(),
        lead: agent.lead,
        status: agent.status.clone(),
        task: agent.task.clone(),
        activity: agent.activity.clone(),
        files: agent.files.clone(),
    }
}

/// `file` relative to `root` (canonical), `/`-separated; `None` outside it.
fn relative(root: &Path, file: &str) -> Option<String> {
    let path = Path::new(file);
    if path.is_relative() {
        return Some(file.replace('\\', "/"));
    }
    let key = canonical_key(path);
    let rest = key.strip_prefix(root).ok()?;
    let parts: Vec<String> = rest.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{OnceLock, Weak, atomic::AtomicUsize, mpsc},
        thread,
    };

    use dove_llm::AbortSignal;

    use super::*;
    use crate::{
        subagent::bus::{Asked, Presence, Receipt, Stored},
        team::state::registry,
    };

    /// One dove's link to the other: payloads reach the other bridge as
    /// from `me`, on a thread of their own (sending never blocks).
    struct Pipe {
        tx: mpsc::Sender<TeamPayload>,
        to: String,
    }

    impl Link for Pipe {
        fn send(&self, to: Option<&str>, payload: TeamPayload) {
            if to.is_none_or(|to| to == self.to) {
                let _ = self.tx.send(payload);
            }
        }
    }

    fn pipe(me: &str, to: &str, bridge: Arc<OnceLock<Weak<Bridge>>>) -> Arc<dyn Link> {
        let (tx, rx) = mpsc::channel::<TeamPayload>();
        let me = me.to_owned();
        thread::spawn(move || {
            for payload in rx {
                // The other bridge may not be there yet.
                let bridge = loop {
                    match bridge.get() {
                        Some(bridge) => break bridge.clone(),
                        None => thread::yield_now(),
                    }
                };
                if let Some(bridge) = bridge.upgrade() {
                    bridge.receive(&me, payload);
                }
            }
        });
        Arc::new(Pipe { tx, to: to.to_owned() })
    }

    fn person(id: &str, name: &str, handle: &str) -> Person {
        Person { id: id.into(), name: name.into(), handle: handle.into() }
    }

    /// Alice's dove (A: her lead `Flock`) and Bob's (B: his lead `Flock`
    /// and its worker `Worker1`, on "add CSV import"), in one session.
    struct Pair {
        roots: [PathBuf; 2],
        a: Arc<Bridge>,
        b: Arc<Bridge>,
        alice: Arc<Member>,
        bob: Arc<Member>,
        worker: Arc<Member>,
    }

    impl Drop for Pair {
        fn drop(&mut self) {
            for root in &self.roots {
                registry().close(root);
            }
        }
    }

    fn pair(test: &str) -> Pair {
        let roots = ["a", "b"].map(|side| {
            let dir = std::env::temp_dir().join(format!("dove-bridge-{test}-{side}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        });
        let (team_a, team_b) = (registry().open(&roots[0]), registry().open(&roots[1]));
        team_a.upsert_person(person("b", "Bob", "bob"));
        team_b.upsert_person(person("a", "Alice", "alice"));
        let (cell_a, cell_b) = (Arc::new(OnceLock::new()), Arc::new(OnceLock::new()));
        let (hub_a, hub_b) = (Hub::new(), Hub::new());
        let alice = hub_a.join_root(None, None, Arc::new(|_| {}));
        alice.set_presence(Presence::Working, None);
        let a = Arc::new(Bridge::on(hub_a, team_a, pipe("a", "b", cell_b.clone())));
        // B's bridge starts before its agents: its run takes their store.
        let b = Arc::new(Bridge::on(hub_b.clone(), team_b, pipe("b", "a", cell_a.clone())));
        let _ = cell_a.set(Arc::downgrade(&a));
        let _ = cell_b.set(Arc::downgrade(&b));
        let bob = hub_b.join_root(None, None, Arc::new(|_| {}));
        bob.set_presence(Presence::Working, None);
        let worker = bob.join_child("Worker1", "worker", "fake/m1", None);
        worker.record_start("worker", Some("worker"), "add CSV import");
        worker.set_presence(Presence::Working, None);
        Pair { roots, a, b, alice, bob, worker }
    }

    /// Wait (boundedly) until `check` holds.
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::yield_now();
        }
    }

    fn roster(member: &Member) -> String {
        member.roster().unwrap()
    }

    /// `member`'s next unread messages, waiting for one.
    fn unread(member: &Member) -> Vec<Stored> {
        member.inbox(true, 20, Duration::from_secs(10), &AbortSignal::default()).unwrap()
    }

    fn connected(test: &str) -> Pair {
        let p = pair(test);
        eventually("Bob's worker on Alice's bus", || roster(&p.alice).contains("@bob/Worker1"));
        eventually("Alice's lead on Bob's bus", || roster(&p.worker).contains("@alice/Flock"));
        p
    }

    #[test]
    fn messages_cross_both_ways() {
        let p = connected("mail");
        let sent = p.alice.send(Some("@bob/Worker1"), "I'm changing src/api.rs", None, false, &[]).unwrap();
        assert_eq!(sent.receipts, [("bob/Worker1".into(), Receipt::Remote)]);
        let got = unread(&p.worker);
        assert_eq!((got[0].from.as_str(), got[0].body.as_str()), ("alice/Flock", "I'm changing src/api.rs"));

        // `@alice` is her lead; a reply keeps the thread on her side.
        p.worker.send(Some("@alice"), "ok, I'll stay out of it", Some(got[0].id), false, &[]).unwrap();
        let back = unread(&p.alice);
        assert_eq!((back[0].from.as_str(), back[0].body.as_str()), ("bob/Worker1", "ok, I'll stay out of it"));
        assert_eq!(back[0].reply_to, Some(sent.id));

        // Mail for a name nobody has here goes to the leads.
        let lost = p.a.shared.proxy("b", "Worker1").unwrap();
        lost.deliver("Gone", MessageKind::Message, "anyone?", None, |_| {}).unwrap();
        assert_eq!(unread(&p.alice)[0].body, "anyone?");
        assert!(p.bob.send(Some("@alice/Nobody"), "?", None, false, &[]).unwrap_err().contains("@alice/Flock"));
    }

    #[test]
    fn questions_are_answered_across() {
        let p = connected("ask");
        let alice = p.alice.clone();
        let asking =
            thread::spawn(move || alice.ask("@bob/Worker1", "Which lines of api.rs?", Duration::from_secs(10), &AbortSignal::default()));
        let question = unread(&p.worker).remove(0);
        assert_eq!((question.kind, question.from.as_str()), (MessageKind::Question, "alice/Flock"));
        p.worker.answer(question.id, "40-52").unwrap();
        match asking.join().unwrap().unwrap() {
            Asked::Answered { answer, .. } => assert_eq!((answer.from.as_str(), answer.body.as_str()), ("bob/Worker1", "40-52")),
            other => panic!("{other:?}"),
        }

        // A remote worker asks; its answer finds it on its dove.
        let worker = p.worker.clone();
        let asking = thread::spawn(move || worker.ask("@alice", "May I rename parse()?", Duration::from_secs(10), &AbortSignal::default()));
        let question = unread(&p.alice).remove(0);
        assert_eq!((question.kind, question.from.as_str()), (MessageKind::Question, "bob/Worker1"));
        p.alice.answer(question.id, "yes").unwrap();
        match asking.join().unwrap().unwrap() {
            Asked::Answered { answer, .. } => assert_eq!((answer.from.as_str(), answer.body.as_str()), ("alice/Flock", "yes")),
            other => panic!("{other:?}"),
        }

        // A teammate leaving ends a question to their agent.
        let alice = p.alice.clone();
        let asking = thread::spawn(move || alice.ask("@bob/Worker1", "Still there?", Duration::from_secs(10), &AbortSignal::default()));
        unread(&p.worker);
        p.a.person_left("b");
        assert!(asking.join().unwrap().unwrap_err().contains("finished without answering"));
        assert!(!roster(&p.alice).contains("Teammates"));
        assert!(p.alice.send(Some("@bob/Worker1"), "?", None, false, &[]).is_err());
        assert!(p.alice.briefing().unwrap().contains("Bob left"));
    }

    #[test]
    fn the_roster_shows_teammates_agents() {
        let p = connected("roster");
        let file = format!("{}/src/api.rs", p.b.shared.team.root().display()).replace('\\', "/");
        // A file outside the repository is left out (absolute on every platform).
        let outside = std::env::temp_dir().join("elsewhere").join("x.rs").display().to_string();
        p.worker.record_activity("edit: src/api.rs", &[file, outside]);
        eventually("the worker's file", || roster(&p.alice).contains("changed: src/api.rs\n"));
        let listed = roster(&p.alice);
        assert!(listed.contains("Teammates (Live Share"), "{listed}");
        assert!(listed.contains("- @bob/Flock — Bob's lead, working\n"), "{listed}");
        assert!(
            listed.contains(
                "- @bob/Worker1 — Bob's worker, working — task: \"add CSV import\"; now: edit: src/api.rs; changed: src/api.rs\n"
            ),
            "{listed}"
        );
        assert!(!listed.contains("Other Flock sessions"), "{listed}");
        let mine = p.a.local_agents();
        assert_eq!((mine.len(), mine[0].name.as_str(), mine[0].lead), (1, "Flock", true));

        // A worker that leaves leaves teammates' rosters.
        p.worker.leave();
        eventually("the worker gone", || !roster(&p.alice).contains("@bob/Worker1"));
        assert_eq!(
            p.a.check(Duration::from_secs(10)).iter().map(|(person, rtt)| (person.handle.as_str(), rtt.is_some())).collect::<Vec<_>>(),
            [("bob", true)]
        );
    }

    #[test]
    fn notices_reach_leads_without_waking_them() {
        let p = connected("notice");
        p.alice.set_presence(Presence::Idle, None);
        let pings = Arc::new(AtomicUsize::new(0));
        let counter = pings.clone();
        p.alice.connect(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        p.a.person_joined(&person("c", "Carol", "carol"));
        p.a.notice("health check: Bob's dove answers in 12 ms");
        assert_eq!(pings.load(Ordering::SeqCst), 0);
        assert!(!p.alice.has_pending());
        let briefing = p.alice.briefing().unwrap();
        assert!(briefing.contains("Carol joined. Their agents are @carol/<name>"), "{briefing}");
        assert!(briefing.contains("health check"), "{briefing}");
        assert_eq!(p.worker.briefing(), None, "workers don't get notices");
    }

    #[test]
    fn stopping_takes_teammates_off_the_bus() {
        let mut p = connected("stop");
        let mut b = std::mem::replace(&mut p.b, p.a.clone());
        // The other side's pipe may hold it for a moment.
        let deadline = Instant::now() + Duration::from_secs(10);
        let bridge = loop {
            match Arc::try_unwrap(b) {
                Ok(bridge) => break bridge,
                Err(again) => b = again,
            }
            assert!(Instant::now() < deadline, "the bridge stayed shared");
            thread::yield_now();
        };
        bridge.stop();
        assert!(!roster(&p.worker).contains("@alice/"));
        assert!(p.worker.send(Some("@alice"), "?", None, false, &[]).is_err());
    }

    /// Drops whatever is sent.
    struct Nowhere;

    impl Link for Nowhere {
        fn send(&self, _: Option<&str>, _: TeamPayload) {}
    }

    /// A dove's lead, as published.
    fn lead() -> AgentInfo {
        AgentInfo {
            name: "Flock".into(),
            role: "lead".into(),
            lead: true,
            status: "working".into(),
            task: None,
            activity: None,
            files: Vec::new(),
        }
    }

    #[test]
    fn agents_sent_before_the_join_apply_on_it() {
        let root = std::env::temp_dir().join(format!("dove-bridge-early-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let team = registry().open(&root);
        let hub = Hub::new();
        let alice = hub.join_root(None, None, Arc::new(|_| {}));
        let bridge = Bridge::on(hub, team, Arc::new(Nowhere));
        bridge.receive("b", TeamPayload::Agents { agents: vec![lead()] });
        assert!(!roster(&alice).contains("@bob/"), "not in the session yet");
        bridge.person_joined(&person("b", "Bob", "bob"));
        let listed = roster(&alice);
        registry().close(&root);
        assert!(listed.contains("- @bob/Flock — Bob's lead, working\n"), "{listed}");
        assert_eq!(alice.send(Some("@bob"), "hi", None, false, &[]).unwrap().receipts[0].1, Receipt::Remote);
    }

    #[test]
    fn a_teammate_who_leaves_as_their_agents_arrive_stays_gone() {
        let root = std::env::temp_dir().join(format!("dove-bridge-leaving-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let team = registry().open(&root);
        let hub = Hub::new();
        let alice = hub.join_root(None, None, Arc::new(|_| {}));
        let bridge = Arc::new(Bridge::on(hub, team, Arc::new(Nowhere)));
        // Rounds, as the two interleave differently each time.
        let left_behind = (0..2000).find_map(|round| {
            bridge.person_joined(&person("b", "Bob", "bob"));
            let arriving = {
                let bridge = bridge.clone();
                thread::spawn(move || bridge.receive("b", TeamPayload::Agents { agents: vec![lead()] }))
            };
            bridge.person_left("b");
            arriving.join().unwrap();
            // Their notices would pile up.
            alice.briefing();
            let listed = roster(&alice);
            listed.contains("@bob/").then(|| format!("round {round}: {listed}"))
        });
        registry().close(&root);
        assert_eq!(left_behind, None);
    }
}
