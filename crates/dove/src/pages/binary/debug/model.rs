//! One binary's debugging session: the calls to the engine's debugger
//! tools and what they found.

use std::collections::HashMap;

use dove_binary::{
    Client,
    wire::{
        BinaryRef,
        debug::{self, Expression, Extent, Location, Memory, Register, Run, RunState, Stop, StopReason},
        flow::{FlowKind, FlowPage, FlowQuestion, What},
        functions::{FunctionPage, ListFunctions},
        settle::{Settled, settle},
    },
};
use gpui_kit::*;
use serde_json::Value;

use crate::{
    ai::binary::{DebugTarget, debug_targets},
    binary::session::{BinaryKey, BinarySession, Place, SessionEvent},
};

/// Bytes of the stack the Stack tab reads at the stack pointer.
const STACK_BYTES: usize = 256;
/// How far past a live value an address still reads as that value plus an
/// offset ("v1 + 0x100").
const NEAR_VALUE: u64 = 0x1000;

/// Bytes the Memory tab reads: six rows, as the frame shows.
const MEMORY_BYTES: usize = 48;
/// Instructions one Step over runs at most before it gives the line up.
const MAX_LINE_STEPS: usize = 64;
/// Registers the paused instruction reads that are traced for live
/// values at most.
const MAX_TRACED: usize = 4;
/// Most functions read for the Stack tab's names.
const MAX_FUNCTIONS: usize = 64 * ListFunctions::MAX_LIMIT;
/// Waits of 200 ms for the paused function's C to load.
const LINES_WAIT: usize = 40;
/// Console text kept.
const MAX_CONSOLE: usize = 256 * 1024;

/// Where the session is.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// No session; breakpoints may wait for one.
    Idle,
    /// No debug target can start the program: state 09 shows (until "Not
    /// now").
    NoTarget,
    Starting,
    Paused,
    Running,
    /// The program ended (its exit code, when it exited).
    Ended(Option<i64>),
    Failed(SharedString),
}

/// A breakpoint: placed in the process while a session runs, kept for the
/// next session otherwise. Numbered from 1 in the order set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakpoint {
    pub number: usize,
    /// The stored binary's address.
    pub address: u64,
    /// Where the process has it, while it does.
    pub runtime: Option<u64>,
}

/// A value of the pseudocode seen live: the variable a line assigns and
/// what it holds now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveValue {
    /// The instruction whose result the variable is (the line citing it
    /// shows it).
    pub site: u64,
    pub name: String,
    pub value: u64,
}

/// The Memory tab: where it reads and what it found.
#[derive(Clone, Debug, Default)]
pub struct MemoryRead {
    pub expression: String,
    pub memory: Option<Memory>,
    pub error: Option<SharedString>,
    /// A string of the paused line found in it: the text and where.
    pub found: Option<(String, std::ops::Range<usize>)>,
}

/// The binary's debugger.
pub struct Debugger {
    session: WeakEntity<BinarySession>,
    key: BinaryKey,
    window: Option<AnyWindowHandle>,
    /// The connection the session started on (kept through a reconnect).
    client: Option<Client>,
    binary: Option<BinaryRef>,
    target: Option<DebugTarget>,
    phase: Phase,
    stop: Option<Stop>,
    /// The registers at the stop before this one.
    previous: Option<Vec<Register>>,
    breakpoints: Vec<Breakpoint>,
    next_number: usize,
    memory: MemoryRead,
    stack: Option<Memory>,
    functions: Vec<Extent>,
    console: String,
    server_output: Option<String>,
    values: Vec<LiveValue>,
    /// A call is under way (the buttons wait).
    busy: bool,
    /// Reading the session an agent opened or moved.
    following: Option<Task<()>>,
    /// The run-time address an agent read, for the Memory tab once the
    /// live values are known.
    agent_memory: Option<u64>,
    /// The session's bottom tabs are up.
    tools_shown: bool,
    /// The C views decorated, redecorated as their lines land.
    watched: HashMap<EntityId, (WeakEntity<crate::pages::binary::code::CodeView>, Subscription)>,
    task: Option<Task<()>>,
    _subscription: Subscription,
}

#[derive(Default)]
struct Registry(HashMap<(EntityId, BinaryKey), Entity<Debugger>>);

impl Global for Registry {}

impl Debugger {
    /// The debugger of `key` in `session`, made the first time.
    pub fn of(session: &Entity<BinarySession>, key: BinaryKey, cx: &mut App) -> Entity<Debugger> {
        let id = (session.entity_id(), key);
        if let Some(debugger) = cx.try_global::<Registry>().and_then(|registry| registry.0.get(&id)) {
            return debugger.clone();
        }
        let debugger = cx.new(|cx| Debugger::new(session, key, cx));
        cx.default_global::<Registry>().0.insert(id, debugger.clone());
        debugger
    }

    fn new(session: &Entity<BinarySession>, key: BinaryKey, cx: &mut Context<Self>) -> Debugger {
        let subscription = cx.subscribe(session, move |this, _, event: &SessionEvent, cx| match *event {
            // A document opened or came forward: it gets the decorations.
            SessionEvent::Navigated(at) | SessionEvent::Activated(at) | SessionEvent::Selected(at) if at == key => {
                this.decorate(cx);
            }
            SessionEvent::Closed(at) if at == key => {
                this.end_session(cx);
                let id = (this.session.entity_id(), key);
                cx.default_global::<Registry>().0.remove(&id);
            }
            _ => {}
        });
        Debugger {
            session: session.downgrade(),
            key,
            window: None,
            client: None,
            binary: None,
            target: None,
            phase: Phase::Idle,
            stop: None,
            previous: None,
            breakpoints: Vec::new(),
            next_number: 1,
            memory: MemoryRead::default(),
            stack: None,
            functions: Vec::new(),
            console: String::new(),
            server_output: None,
            values: Vec::new(),
            busy: false,
            following: None,
            agent_memory: None,
            tools_shown: false,
            watched: HashMap::new(),
            task: None,
            _subscription: subscription,
        }
    }

    pub fn key(&self) -> BinaryKey {
        self.key
    }

    pub fn session(&self) -> &WeakEntity<BinarySession> {
        &self.session
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn stop_info(&self) -> Option<&Stop> {
        self.stop.as_ref()
    }

    pub fn previous_registers(&self) -> Option<&[Register]> {
        self.previous.as_deref()
    }

    pub fn breakpoints(&self) -> &[Breakpoint] {
        &self.breakpoints
    }

    pub fn memory(&self) -> &MemoryRead {
        &self.memory
    }

    pub fn stack(&self) -> Option<&Memory> {
        self.stack.as_ref()
    }

    pub fn functions(&self) -> &[Extent] {
        &self.functions
    }

    pub fn console(&self) -> &str {
        &self.console
    }

    pub fn server_output(&self) -> Option<&str> {
        self.server_output.as_deref()
    }

    pub fn values(&self) -> &[LiveValue] {
        &self.values
    }

    pub fn target(&self) -> Option<&DebugTarget> {
        self.target.as_ref()
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// A session is open (the paused bar shows).
    pub fn is_live(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Paused | Phase::Running | Phase::Ended(_) | Phase::Failed(_))
    }

    /// The binary's file name, as the bar and state 09 name the program.
    pub fn program_name(&self, cx: &App) -> SharedString {
        self.session.upgrade().and_then(|session| session.read(cx).get(self.key).map(|binary| binary.name.clone())).unwrap_or_default()
    }

    /// The binary's format ("ELF", "PE"), when known.
    pub fn format(&self, cx: &App) -> Option<SharedString> {
        let session = self.session.upgrade()?;
        session.read(cx).get(self.key)?.facts.as_ref().map(|facts| facts.format.clone())
    }

    /// The breakpoint number the process stopped at.
    pub fn hit_breakpoint(&self) -> Option<usize> {
        let stop = self.stop.as_ref()?;
        let pc = stop.pc?;
        self.breakpoints.iter().find(|breakpoint| breakpoint.runtime == Some(pc)).map(|breakpoint| breakpoint.number)
    }

    /// The value of a register or of a live variable, for memory
    /// expressions.
    pub fn value_of(&self, name: &str) -> Option<u64> {
        self.stop
            .as_ref()
            .and_then(|stop| stop.register(name))
            .or_else(|| self.values.iter().find(|value| value.name == name).map(|value| value.value))
    }

    /// F5 and Continue: start a session, or resume the paused one.
    pub fn start_or_continue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window = Some(window.window_handle());
        match self.phase {
            Phase::Paused => self.run(Run::Continue, cx),
            Phase::Starting | Phase::Running => {}
            Phase::Idle | Phase::NoTarget | Phase::Ended(_) | Phase::Failed(_) => self.open(cx),
        }
    }

    /// "Not now": state 09 goes away.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::NoTarget {
            self.phase = Phase::Idle;
            self.refresh_chrome(cx);
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let Some(target) = debug_targets().into_iter().find(|target| !target.program.trim().is_empty()) else {
            self.phase = Phase::NoTarget;
            self.refresh_chrome(cx);
            return;
        };
        let ready = session.update(cx, |session, _| session.when_ready(self.key));
        self.target = Some(target.clone());
        self.phase = Phase::Starting;
        self.reset_views();
        self.busy = true;
        self.refresh_chrome(cx);
        let session = session.downgrade();
        let key = self.key;
        self.task = Some(cx.spawn(async move |this, cx| {
            if let Err(message) = ready.await {
                let _ = this.update(cx, |this, cx| this.fail(message, cx));
                return;
            }
            let Ok(Some((client, binary))) = session.update(cx, |session, _| {
                let open = session.get(key)?;
                Some((open.client.clone()?, open.reference()?))
            }) else {
                let _ = this.update(cx, |this, cx| this.fail("The binary isn't open.".into(), cx));
                return;
            };
            let _ = this.update(cx, |this, _| {
                this.client = Some(client.clone());
                this.binary = Some(binary.clone());
            });
            // An agent's session on this binary is the view's too: take it
            // up rather than start a second (the engine allows one).
            if let Ok(found) = existing(&client, &binary).await {
                let _ = this.update(cx, |this, cx| this.take_up(found, cx));
                return;
            }
            let opened = call(&client, "debug_open", debug::open(&binary, &target.profile())).await;
            let stop = match opened {
                Ok(reply) if reply["status"] == "complete" || reply["status"] == "partial" => Stop::parse(&reply),
                Ok(reply) => {
                    let message = dove_binary::wire::common::reply_message(&reply, "The debug target could not start the program.");
                    let _ = this.update(cx, |this, cx| this.fail(message.into(), cx));
                    return;
                }
                Err(message) => {
                    let _ = this.update(cx, |this, cx| this.fail(message, cx));
                    return;
                }
            };
            let pending: Vec<u64> =
                this.update(cx, |this, _| this.breakpoints.iter().map(|breakpoint| breakpoint.address).collect()).unwrap_or_default();
            for address in pending {
                let placed = call(&client, "debug_breakpoint", debug::breakpoint(&binary, true, &Location::Static(address))).await;
                let _ = this.update(cx, |this, cx| {
                    this.placed(address, placed.and_then(|reply| debug::parse_breakpoint_set(&reply).map_err(Into::into)), cx)
                });
            }
            let _ = this.update(cx, |this, cx| {
                this.land(stop, false, cx);
                // Run to the first breakpoint, as F5 does.
                if this.phase == Phase::Paused {
                    this.run(Run::Continue, cx);
                }
            });
            let functions = list_functions(&client, &binary).await;
            let _ = this.update(cx, |this, cx| {
                this.functions = functions;
                cx.notify();
            });
        }));
    }

    /// An agent opened, ran or read this binary's debugger (and read the
    /// memory at `memory`): show its session where it stands, as if it were
    /// yours. With no connection left (an agent closed it), the session
    /// shown ends.
    pub fn follow(&mut self, memory: Option<u64>, cx: &mut Context<Self>) {
        // The view's own call lands with the state it leaves.
        if self.busy {
            return;
        }
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let Some((client, binary)) = session.read(cx).get(self.key).and_then(|open| Some((open.client.clone()?, open.reference()?))) else {
            return;
        };
        if self.window.is_none() {
            self.window =
                session.read(cx).workspace().upgrade().and_then(|workspace| crate::projects::window_of(workspace.entity_id(), cx));
        }
        self.following = Some(cx.spawn(async move |this, cx| {
            let found = existing(&client, &binary).await;
            let _ = this.update(cx, |this, cx| {
                if this.busy {
                    return;
                }
                match found {
                    Ok(found) => {
                        this.client = Some(client);
                        this.binary = Some(binary);
                        this.agent_memory = memory.or(this.agent_memory);
                        this.take_up(found, cx);
                    }
                    Err(_) if matches!(this.phase, Phase::Paused | Phase::Running) => this.end_session(cx),
                    Err(_) => {}
                }
            });
        }));
    }

    /// Show `found`, a session the engine has for this binary: its target,
    /// its breakpoints (numbered after yours) and its stop.
    fn take_up(&mut self, found: Existing, cx: &mut Context<Self>) {
        if let Some(target) = found.profile.and_then(|profile| debug_targets().into_iter().find(|target| target.profile() == profile)) {
            self.target = Some(target);
        } else if self.target.is_none() {
            self.target = debug_targets().into_iter().find(|target| !target.program.trim().is_empty());
        }
        for placed in found.breakpoints {
            let address = placed.static_address.unwrap_or(placed.address);
            match self.breakpoints.iter_mut().find(|breakpoint| breakpoint.address == address) {
                Some(known) => known.runtime = Some(placed.address),
                None => {
                    self.breakpoints.push(Breakpoint { number: self.next_number, address, runtime: Some(placed.address) });
                    self.next_number += 1;
                }
            }
        }
        let unchanged = self.phase == Phase::Paused
            && self.stop.as_ref().is_some_and(|known| known.pc == found.stop.pc && known.state == found.stop.state);
        if unchanged {
            // Only the memory read may be new.
            if let Some(address) = self.agent_memory.take() {
                let expression = self.name_address(address);
                self.fetch_memory(Some(expression), cx);
            }
            self.refresh_chrome(cx);
            return;
        }
        self.busy = false;
        self.land(found.stop, false, cx);
        if self.functions.is_empty()
            && let Some((client, binary)) = self.connection()
        {
            cx.spawn(async move |this, cx| {
                let functions = list_functions(&client, &binary).await;
                let _ = this.update(cx, |this, cx| {
                    this.functions = functions;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// `address` as the Memory tab names it: from the live value it is
    /// at or just past ("v1 + 0x100"), else in hex.
    fn name_address(&self, address: u64) -> String {
        self.values
            .iter()
            .filter(|value| value.value <= address && address - value.value < NEAR_VALUE)
            .min_by_key(|value| address - value.value)
            .map(|value| match address - value.value {
                0 => value.name.clone(),
                offset => format!("{} + 0x{offset:x}", value.name),
            })
            .unwrap_or_else(|| format!("0x{address:x}"))
    }

    fn fail(&mut self, message: SharedString, cx: &mut Context<Self>) {
        self.busy = false;
        self.phase = Phase::Failed(message);
        self.refresh_chrome(cx);
    }

    fn reset_views(&mut self) {
        self.stop = None;
        self.previous = None;
        self.memory = MemoryRead::default();
        self.stack = None;
        self.console.clear();
        self.server_output = None;
        self.values.clear();
        for breakpoint in &mut self.breakpoints {
            breakpoint.runtime = None;
        }
    }

    fn placed(&mut self, address: u64, placed: Result<(u64, Option<u64>), SharedString>, cx: &mut Context<Self>) {
        match placed {
            Ok((runtime, _)) => {
                if let Some(breakpoint) = self.breakpoints.iter_mut().find(|breakpoint| breakpoint.address == address) {
                    breakpoint.runtime = Some(runtime);
                }
            }
            Err(message) => self.note(format!("Breakpoint at 0x{address:x}: {message}"), cx),
        }
        cx.notify();
    }

    fn note(&self, text: String, cx: &mut Context<Self>) {
        if let Some(session) = self.session.upgrade() {
            let key = self.key;
            session.update(cx, |session, cx| session.note(Some(key), crate::binary::session::NoteLevel::Warning, text, cx));
        }
    }

    pub fn step_over(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Paused || self.busy {
            return;
        }
        let Some((client, binary)) = self.connection() else {
            return;
        };
        let start = self.stop.clone().unwrap_or_default();
        self.busy = true;
        cx.notify();
        let breakpoints: Vec<u64> = self.breakpoints.iter().filter_map(|breakpoint| breakpoint.runtime).collect();
        self.task = Some(cx.spawn(async move |this, cx| {
            let stop = step_line(&client, &binary, start, &breakpoints).await;
            let _ = this.update(cx, |this, cx| match stop {
                Ok(stop) => this.land(stop, true, cx),
                Err(message) => this.fail(message, cx),
            });
        }));
    }

    pub fn step_into(&mut self, cx: &mut Context<Self>) {
        self.run(Run::Step, cx);
    }

    pub fn interrupt(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Running {
            self.run(Run::Interrupt, cx);
        }
    }

    fn connection(&self) -> Option<(Client, BinaryRef)> {
        Some((self.client.clone()?, self.binary.clone()?))
    }

    fn run(&mut self, run: Run, cx: &mut Context<Self>) {
        let ready = match run {
            Run::Interrupt | Run::Wait => self.phase == Phase::Running,
            Run::Continue | Run::Step => self.phase == Phase::Paused && !self.busy,
        };
        let Some((client, binary)) = self.connection().filter(|_| ready) else {
            return;
        };
        if run == Run::Continue {
            self.phase = Phase::Running;
            self.refresh_chrome(cx);
        }
        self.busy = true;
        cx.notify();
        self.task = Some(cx.spawn(async move |this, cx| {
            let mut run = run;
            loop {
                let reply = call(&client, "debug_run", debug::run(&binary, run)).await;
                let stop = match reply {
                    Ok(reply) => Stop::parse(&reply),
                    Err(message) => {
                        let _ = this.update(cx, |this, cx| this.fail(message, cx));
                        return;
                    }
                };
                if stop.state != RunState::Running {
                    let _ = this.update(cx, |this, cx| this.land(stop, run == Run::Step, cx));
                    return;
                }
                // Still running: keep waiting, showing what it printed.
                let alive = this.update(cx, |this, cx| {
                    this.append_console(stop.console.as_deref());
                    this.phase = Phase::Running;
                    this.refresh_chrome(cx);
                });
                if alive.is_err() {
                    return;
                }
                run = Run::Wait;
            }
        }));
    }

    /// Stop: the program the target started is killed and the session
    /// ends; its tabs and bar go away.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if !self.is_live() {
            return;
        }
        if let Some((client, binary)) = self.connection() {
            cx.background_spawn(async move {
                let _ = client.call("debug_close", debug::close(&binary)).await;
            })
            .detach();
        }
        self.end_session(cx);
    }

    fn end_session(&mut self, cx: &mut Context<Self>) {
        self.task = None;
        self.client = None;
        self.binary = None;
        self.busy = false;
        self.phase = Phase::Idle;
        self.reset_views();
        self.refresh_chrome(cx);
        let window = self.window;
        if let (Some(session), Some(window)) = (self.session.upgrade(), window)
            && std::mem::take(&mut self.tools_shown)
        {
            cx.defer(move |cx| {
                let _ = cx.update_window(window, |_, window, cx| super::close_tools(&session, window, cx));
            });
        }
    }

    /// F9: set or clear a breakpoint on the selected line of the function
    /// in front.
    pub fn toggle_breakpoint_at_selection(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let Some(address) = super::decorate::selected_address(&session, self.key, cx) else {
            return;
        };
        self.toggle_breakpoint(address, cx);
    }

    /// Set a breakpoint at the stored binary's `address`, or clear the one
    /// there.
    pub fn toggle_breakpoint(&mut self, address: u64, cx: &mut Context<Self>) {
        let set = !self.breakpoints.iter().any(|breakpoint| breakpoint.address == address);
        if set {
            self.breakpoints.push(Breakpoint { number: self.next_number, address, runtime: None });
            self.next_number += 1;
        } else {
            self.breakpoints.retain(|breakpoint| breakpoint.address != address);
        }
        self.refresh_chrome(cx);
        // Placed now when the process is stopped; else when it next starts
        // (a running process can't take one).
        let Some((client, binary)) = self.connection().filter(|_| self.phase == Phase::Paused) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let reply = call(&client, "debug_breakpoint", debug::breakpoint(&binary, set, &Location::Static(address))).await;
            let _ = this.update(cx, |this, cx| {
                if set {
                    this.placed(address, reply.and_then(|reply| debug::parse_breakpoint_set(&reply).map_err(Into::into)), cx);
                } else if let Err(message) = reply {
                    this.note(format!("Breakpoint at 0x{address:x}: {message}"), cx);
                }
            });
        })
        .detach();
    }

    /// Read the Memory tab at `expression` (`v1 + 0x100`, `rsp`, `0x…`).
    pub fn read_memory_at(&mut self, expression: String, cx: &mut Context<Self>) {
        self.memory.expression = expression;
        self.fetch_memory(None, cx);
    }

    /// The process stopped (or ended): read what the tabs show, decorate
    /// the code, show where.
    fn land(&mut self, mut stop: Stop, stepped: bool, cx: &mut Context<Self>) {
        self.busy = false;
        // A step over a call ends on a breakpoint of its own at the return:
        // still a step, unless one of the user's is there.
        let user_breakpoint = stop.pc.is_some_and(|pc| self.breakpoints.iter().any(|breakpoint| breakpoint.runtime == Some(pc)));
        if stepped && stop.reason == Some(StopReason::Breakpoint) && !user_breakpoint {
            stop.reason = Some(StopReason::Step);
        }
        self.append_console(stop.console.as_deref());
        if let Some(before) = self.stop.take() {
            self.previous = Some(before.registers);
        }
        self.phase = match stop.state {
            RunState::Stopped => Phase::Paused,
            RunState::Running => Phase::Running,
            RunState::Exited => Phase::Ended(stop.exit_code),
            RunState::Lost => Phase::Failed(stop.message.clone().unwrap_or_else(|| "The debug server went away.".into()).into()),
            RunState::Closed | RunState::None => Phase::Failed(stop.message.clone().unwrap_or_default().into()),
        };
        let paused = stop.is_paused();
        let place = stop.mapping.function.clone().map(|(entry, name)| Place {
            function: Some(entry),
            address: stop.mapping.static_address,
            name: Some(name.into()),
        });
        self.stop = Some(stop);
        if !stepped {
            // Values seen on an earlier stop may have changed since.
            self.values.clear();
        }
        if paused && let (Some(session), Some(place)) = (self.session.upgrade(), place) {
            let key = self.key;
            session.update(cx, |session, cx| session.navigate(key, place, cx));
        }
        self.refresh_chrome(cx);
        self.fetch_stop_views(cx);
    }

    fn append_console(&mut self, output: Option<&str>) {
        let Some(output) = output.filter(|output| !output.is_empty()) else {
            return;
        };
        self.console.push_str(output);
        if self.console.len() > MAX_CONSOLE {
            let cut = self.console.ceil_char_boundary(self.console.len() - MAX_CONSOLE);
            self.console.drain(..cut);
        }
    }

    /// After a stop: the stack, the live values, the memory, the target's
    /// output.
    fn fetch_stop_views(&mut self, cx: &mut Context<Self>) {
        let Some((client, binary)) = self.connection() else {
            return;
        };
        let Some(stop) = self.stop.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let state = call(&client, "debug_read", debug::read_state(&binary)).await;
            let output = state.ok().as_ref().and_then(debug::server_output);
            let _ = this.update(cx, |this, cx| {
                this.server_output = output;
                cx.notify();
            });
            if !stop.is_paused() {
                return;
            }
            if let Some(sp) = stop.sp() {
                let stack = call(&client, "debug_read", debug::read_memory(&binary, &Location::Runtime(sp), STACK_BYTES)).await;
                let _ = this.update(cx, |this, cx| {
                    this.stack = stack.ok().and_then(|reply| Memory::parse(&reply).ok());
                    cx.notify();
                });
            }
            // The C of the paused function may still be on its way.
            let mut lines = Vec::new();
            for _ in 0..LINES_WAIT {
                match this.update(cx, |this, cx| super::decorate::function_lines(this, cx)) {
                    Ok(found) if !found.is_empty() => {
                        lines = found;
                        break;
                    }
                    Ok(_) => cx.background_executor().timer(std::time::Duration::from_millis(200)).await,
                    Err(_) => return,
                }
            }
            let values = live_values(&client, &binary, &stop, &lines).await;
            let _ = this.update(cx, |this, cx| {
                for value in values {
                    this.values.retain(|known| known.name != value.name);
                    this.values.push(value);
                }
                this.decorate(cx);
                // What an agent read, named from the values now known;
                // else the paused line's memory.
                let expression = match this.agent_memory.take() {
                    Some(address) => Some(this.name_address(address)),
                    None => (this.memory.expression.is_empty() || this.memory.error.is_some())
                        .then(|| super::decorate::memory_expression(this, &lines)),
                };
                this.fetch_memory(expression, cx);
            });
        })
        .detach();
    }

    fn fetch_memory(&mut self, expression: Option<String>, cx: &mut Context<Self>) {
        if let Some(expression) = expression {
            self.memory.expression = expression;
        }
        let Some((client, binary)) = self.connection().filter(|_| self.phase == Phase::Paused) else {
            return;
        };
        let parsed = Expression::parse(&self.memory.expression);
        let Some(address) = parsed.as_ref().and_then(|expression| expression.address(|name| self.value_of(name))) else {
            self.memory.memory = None;
            self.memory.error = Some(format!("Dove can't read at “{}”.", self.memory.expression).into());
            cx.notify();
            return;
        };
        let needles = super::decorate::paused_strings(self, cx);
        cx.spawn(async move |this, cx| {
            let reply = call(&client, "debug_read", debug::read_memory(&binary, &Location::Runtime(address), MEMORY_BYTES)).await;
            let _ = this.update(cx, |this, cx| {
                match reply.and_then(|reply| Memory::parse(&reply).map_err(Into::into)) {
                    Ok(memory) => {
                        this.memory.found = needles.iter().find_map(|needle| {
                            debug::find_all(&memory.bytes, needle.as_bytes()).into_iter().next().map(|range| (needle.clone(), range))
                        });
                        this.memory.memory = Some(memory);
                        this.memory.error = None;
                    }
                    Err(message) => {
                        this.memory.memory = None;
                        this.memory.error = Some(message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The bar on the documents, the decorations, the status words.
    fn refresh_chrome(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let words = match (&self.phase, &self.stop) {
            (Phase::Paused, Some(stop)) => {
                stop.mapping.static_address.or(stop.pc).map(|pc| SharedString::from(format!("Paused · 0x{pc:x}")))
            }
            (Phase::Running, _) => Some("Running".into()),
            _ => None,
        };
        let key = self.key;
        session.update(cx, |session, cx| session.set_status_words(key, words, cx));
        self.decorate(cx);
        let this = cx.entity();
        let open_tools = self.is_live() && !self.tools_shown;
        self.tools_shown |= open_tools;
        let window = self.window;
        let count = (!self.breakpoints.is_empty()).then_some(self.breakpoints.len());
        cx.defer(move |cx| {
            super::bar::show(&this, &session, cx);
            if let Some(window) = window
                && open_tools
            {
                let _ = cx.update_window(window, |_, window, cx| super::show_tools(&this, &session, window, cx));
            }
            crate::pages::binary::bottom::set_tool_count(&session, crate::pages::binary::bottom::Tool::Breakpoints, count, cx);
        });
    }

    /// Decorate `code` again whenever its lines land.
    pub(super) fn watch_code(&mut self, code: &Entity<crate::pages::binary::code::CodeView>, cx: &mut Context<Self>) {
        self.watched.retain(|_, (view, _)| view.upgrade().is_some());
        self.watched.entry(code.entity_id()).or_insert_with(|| {
            let subscription = cx.subscribe(code, |this, _, event: &crate::pages::binary::code::CodeEvent, cx| {
                if *event == crate::pages::binary::code::CodeEvent::Loaded {
                    this.decorate(cx);
                }
            });
            (code.downgrade(), subscription)
        });
    }

    fn decorate(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity();
        cx.defer(move |cx| super::decorate::apply(&this, cx));
    }
}

/// A session the engine has for a binary: the debug target it was opened
/// with, its breakpoints and its last stop.
struct Existing {
    profile: Option<String>,
    breakpoints: Vec<debug::Breakpoint>,
    stop: Stop,
}

/// The session the engine has for `binary`, whoever opened it; the
/// engine's answer when there is none.
async fn existing(client: &Client, binary: &BinaryRef) -> Result<Existing, SharedString> {
    let state = call(client, "debug_read", debug::read_state(binary)).await?;
    let profile = state["connection"]["endpoint"]["profile"].as_str().map(str::to_owned);
    let breakpoints = call(client, "debug_read", debug::read_breakpoints(binary))
        .await
        .ok()
        .and_then(|reply| debug::parse_breakpoints(&reply).ok())
        .unwrap_or_default();
    let stop = Stop::parse(&call(client, "debug_read", debug::read_stop(binary)).await?);
    Ok(Existing { profile, breakpoints, stop })
}

/// Call a debugger tool; an answer the engine refuses or a busy
/// connection's is retried, a failure is the message.
async fn call(client: &Client, tool: &str, arguments: Value) -> Result<Value, SharedString> {
    loop {
        match settle(client.call(tool, arguments.clone()).await) {
            Settled::Answer(reply) => {
                return match reply["status"].as_str() {
                    Some("failed" | "lost" | "unsupported") => {
                        Err(dove_binary::wire::common::reply_message(&reply, "The debugger answered with an error.").into())
                    }
                    _ => Ok(reply),
                };
            }
            Settled::Again { after_ms, .. } => smol::Timer::after(std::time::Duration::from_millis(after_ms.clamp(50, 1000))).await,
            Settled::TooLarge(reply) => return Err(dove_binary::wire::common::reply_message(&reply, "The answer was too large.").into()),
            Settled::Failed(message) => return Err(message.into()),
        };
    }
}

/// Step over one line of C: instructions are stepped (calls run to their
/// return) until the engine maps the pc to another line or another
/// function, a breakpoint is hit, or the program stops for another reason.
async fn step_line(client: &Client, binary: &BinaryRef, start: Stop, breakpoints: &[u64]) -> Result<Stop, SharedString> {
    let line = |stop: &Stop| (stop.mapping.function.as_ref().map(|(entry, _)| *entry), stop.mapping.line.as_ref().map(|line| line.index));
    let from = line(&start);
    let mut stop = start;
    for _ in 0..MAX_LINE_STEPS {
        let call_return = stop
            .instruction
            .as_deref()
            .filter(|instruction| instruction.starts_with("call"))
            .and_then(|_| stop.pc?.checked_add(stop.instruction_length?));
        stop = match call_return {
            // Run the call to its return rather than into it.
            Some(back) if !breakpoints.contains(&back) => {
                call(client, "debug_breakpoint", debug::breakpoint(binary, true, &Location::Runtime(back))).await?;
                let mut reply = call(client, "debug_run", debug::run(binary, Run::Continue)).await?;
                while reply["status"] == "running" {
                    reply = call(client, "debug_run", debug::run(binary, Run::Wait)).await?;
                }
                let _ = call(client, "debug_breakpoint", debug::breakpoint(binary, false, &Location::Runtime(back))).await;
                let stopped = Stop::parse(&reply);
                if stopped.pc != Some(back) {
                    // Something else stopped it inside the call.
                    return Ok(stopped);
                }
                stopped
            }
            _ => Stop::parse(&call(client, "debug_run", debug::run(binary, Run::Step)).await?),
        };
        let left = !stop.is_paused() || line(&stop) != from || stop.mapping.line.is_none();
        let hit = stop.reason == Some(StopReason::Breakpoint) || stop.pc.is_some_and(|pc| breakpoints.contains(&pc));
        if left || hit {
            break;
        }
    }
    Ok(stop)
}

/// The binary's functions as extents, for naming stack words.
async fn list_functions(client: &Client, binary: &BinaryRef) -> Vec<Extent> {
    let mut extents = Vec::new();
    let mut offset = 0;
    while extents.len() < MAX_FUNCTIONS {
        let request = ListFunctions { binary: binary.clone(), offset, limit: ListFunctions::MAX_LIMIT, budget_ms: 15_000 };
        let Ok(reply) = call(client, "list_functions", request.arguments()).await else {
            break;
        };
        let page = FunctionPage::parse(&reply);
        extents.extend(
            page.rows
                .iter()
                .filter_map(|row| Some(Extent { start: row.address, end: row.address.checked_add(row.size?)?, name: row.display_name() })),
        );
        match page.next_offset {
            Some(next) if next > offset => offset = next,
            _ => break,
        }
    }
    extents.sort_by_key(|extent| extent.start);
    extents
}

/// The registers an instruction's text names (`lea rdi,[rbx+101h]` →
/// rdi, rbx), as the engine's register names.
fn instruction_registers(instruction: &str) -> Vec<String> {
    let mut out = Vec::new();
    let operands = instruction.split_once(' ').map_or("", |(_, operands)| operands);
    for word in operands.split(|c: char| !c.is_ascii_alphanumeric()) {
        let name = match word {
            "rax" | "rbx" | "rcx" | "rdx" | "rsi" | "rdi" | "rbp" | "rsp" => word.to_owned(),
            "eax" | "ebx" | "ecx" | "edx" | "esi" | "edi" | "ebp" | "esp" => format!("r{}", &word[1..]),
            _ if word.starts_with('r') && word[1..].trim_end_matches(['d', 'w', 'b']).parse::<u8>().is_ok_and(|n| (8..16).contains(&n)) => {
                format!("r{}", word[1..].trim_end_matches(['d', 'w', 'b']))
            }
            _ if word.starts_with('x') && word[1..].parse::<u8>().is_ok_and(|n| n < 31) => word.to_owned(),
            _ => continue,
        };
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// The variable a line assigns (`    uint64_t v1 = sub_40a1c0(rdi, 0x200);`
/// → `v1`).
pub(super) fn assigned_variable(line: &str) -> Option<&str> {
    let (left, right) = line.split_once(" = ")?;
    if right.starts_with('=') {
        return None;
    }
    let name = left.trim_end().rsplit([' ', '*', '(']).next()?;
    (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') && !name.as_bytes()[0].is_ascii_digit())
        .then_some(name)
}

/// Variables of the C whose values the stopped registers hold: a register
/// the paused instruction reads whose value the engine traces back to one
/// call's result is the variable the line of that call assigns.
async fn live_values(client: &Client, binary: &BinaryRef, stop: &Stop, lines: &[(Vec<u64>, String)]) -> Vec<LiveValue> {
    let (Some(at), Some(instruction)) = (stop.mapping.static_address, stop.instruction.as_deref()) else {
        return Vec::new();
    };
    let mut registers = instruction_registers(instruction);
    // A call's result often still waits in the return register a few lines
    // on (`v1` at the "ustar" check, paused on the next call): traced too.
    let returned = if stop.register("rax").is_some() { "rax" } else { "x0" };
    if !registers.iter().any(|register| register == returned) {
        registers.push(returned.to_owned());
    }
    let mut values = Vec::new();
    for register in registers.into_iter().take(MAX_TRACED) {
        let Some(value) = stop.register(&register) else {
            continue;
        };
        let question = FlowQuestion::Origin { at, what: What::Register(register) };
        let Ok(reply) = call(client, "value_origin", question.arguments(binary, 0)).await else {
            continue;
        };
        let page = FlowPage::parse(&question, &reply);
        // One source only: a value merged from several is none of them.
        let [row] = page.rows.as_slice() else {
            continue;
        };
        if row.kind != Some(FlowKind::CallResult) {
            continue;
        }
        let Some(site) = row.site else {
            continue;
        };
        let assigned = lines.iter().find(|(cited, _)| cited.contains(&site)).and_then(|(_, text)| assigned_variable(text));
        if let Some(name) = assigned
            && !values.iter().any(|known: &LiveValue| known.name == name)
        {
            values.push(LiveValue { site, name: name.to_owned(), value });
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn an_instruction_names_its_registers_by_their_full_names() {
        assert_eq!(instruction_registers("lea rdi,[rbx+101h]"), ["rdi", "rbx"]);
        assert_eq!(instruction_registers("mov eax,dword ptr [r12d+8]"), ["rax", "r12"]);
        assert_eq!(instruction_registers("ret"), Vec::<String>::new());
        assert_eq!(instruction_registers("ldr x0, [x19, #8]"), ["x0", "x19"]);
    }

    #[test]
    fn the_variable_a_line_assigns() {
        assert_eq!(assigned_variable("    uint64_t v1 = sub_40a1c0(rdi, 0x200);"), Some("v1"));
        assert_eq!(assigned_variable("    *(uint64_t*)(rdi + 0x28) = v2;"), None);
        assert_eq!(assigned_variable("    v2 = strtoul(v1 + 0x7c, 0, 8);"), Some("v2"));
        assert_eq!(assigned_variable("    if (v1 == 0) {"), None);
    }
}
