//! An agent's debug session (frame "Run tab · an agent is debugging"):
//! the session the agent's `debug` tool started or moved last is its, and
//! the debugger says so: the console's strip ("Tester's debug session ·
//! you're watching · each move shows in its chat", Take over, as an
//! agent's terminal has) and the toolbar ("Paused by Tester", its controls
//! off, Take over). Take over makes the session yours: the agent's `debug`
//! calls are refused (one waiting for a stop ends) until you hand it back
//! or the session ends.

use gpui_kit::*;

use super::store::{self, DebugStore};
use crate::{
    driving::{Who, who},
    kit::{self, Btn, Role},
    theme::{Tokens, with_alpha},
};

/// What the agent's `debug` calls get once you took the session over.
pub const TAKEN: &str = "The user took over the debug session in dove: it is theirs now, and `debug` can't drive it until \
they hand it back or it ends. Carry on without the debugger, or ask the user what they found";

/// How a session you took over reads to the agent waiting on it.
pub const TAKEN_STATE: &str = "The user took over the debug session";

/// Who drives the session: the call that last moved it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Driver {
    /// The call's transcript item (`dove-tool-3`).
    pub item_id: String,
    /// The worker making it; `None`: the session's own agent.
    pub agent: Option<String>,
    /// You took the session over: the agent's calls are refused.
    pub taken: bool,
}

/// The agent driving the store's session, as the debugger shows it.
pub struct Agent {
    pub role: Role,
    /// "Tester", "Flock".
    pub name: SharedString,
    pub who: Who,
    pub taken: bool,
}

/// The agent driving the session that runs, if one does.
pub fn agent(store: &DebugStore, cx: &App) -> Option<Agent> {
    let driver = store.driver().filter(|_| store.is_active())?;
    let who = who(&driver.item_id, driver.agent.as_deref(), cx)?;
    let (role, name) = match &who.worker {
        Some(worker) => {
            let session = who.session.read(cx);
            let role = crate::tasks::find_agent(session.subagents(), worker).map_or(Role::Worker, crate::tasks::agent_role);
            (role, SharedString::from(role.label()))
        }
        None => (Role::Worker, who.name.clone()),
    };
    Some(Agent { role, name, who, taken: driver.taken })
}

/// The chat of the agent driving the session (a worker's own, else the
/// task's) in the agents panel.
pub fn open_chat(who: &Who, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    let (session, worker) = (who.session.clone(), who.worker.clone());
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, worker, window, cx));
    });
}

/// Make the agent's session yours, or give it back.
pub fn set_taken(taken: bool, cx: &mut App) {
    let store = store::store(cx);
    store.update(cx, |store, cx| {
        if let Some(driver) = store.driver().filter(|driver| driver.taken != taken) {
            let driver = Driver { taken, ..driver.clone() };
            store.set_driver(Some(driver), cx);
        }
    });
}

/// The strip over the debug console while an agent drives the session:
/// whose it is and Take over; once taken, Hand back. `id` keeps its
/// button's id unique where it shows.
pub fn strip(id: &'static str, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let agent = agent(store::read(cx)?, cx)?;
    let who = agent.name.clone();
    let (tint, title, detail, button) = if agent.taken {
        (
            with_alpha(t.blue, 0x1a),
            format!("You have {who}'s debug session"),
            format!("{who} can't drive it until you hand it back"),
            Btn::new(SharedString::from(format!("{id}-hand-back")), "Hand back").small().on_click(|_, _, cx| set_taken(false, cx)),
        )
    } else {
        (
            with_alpha(agent.role.color(t), 0x1a),
            format!("{who}'s debug session"),
            "you're watching \u{b7} each move shows in its chat".to_string(),
            Btn::new(SharedString::from(format!("{id}-take-over")), "Take over").small().on_click(|_, _, cx| set_taken(true, cx)),
        )
    };
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .pl(px(10.))
            .pr(px(8.))
            .rounded(px(6.))
            .bg(tint)
            .text_size(px(12.))
            .whitespace_nowrap()
            .child(kit::role_icon(agent.role, 15., t))
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
            .child(div().min_w_0().overflow_hidden().text_ellipsis().text_color(t.text_muted).child(detail))
            .child(div().flex_1())
            .child(button)
            .into_any_element(),
    )
}

/// What an agent's `start` gets while you debug: it would end your session.
pub const YOURS: &str = "The user is debugging in dove: `start` would end their session. Ask them to stop it, or work with \
the session that runs";

/// The agent's `debug` operations that only read the session.
const READ_OPS: &[&str] = &["breakpoints", "wait", "threads", "stack", "vars", "output"];

/// What an agent's call does to the session.
#[derive(Debug, PartialEq, Eq)]
enum Claim {
    /// It starts one, and drives it once it is under way.
    Start,
    /// It moves the one that runs, and drives it from then on.
    Drive,
    /// It only reads it: whoever drives it still does.
    Read,
}

/// What `op` does, with a session `active` or not, driven by an agent or
/// (`driven` false) by you: a `start` would end a session of yours, so it
/// is refused.
fn claim(op: &str, active: bool, driven: bool) -> Result<Claim, &'static str> {
    if READ_OPS.contains(&op) {
        return Ok(Claim::Read);
    }
    if op == "start" {
        return if active && !driven { Err(YOURS) } else { Ok(Claim::Start) };
    }
    Ok(Claim::Drive)
}

/// Whether the agent's `op` may run on the store's session: no once you
/// took it over (while it runs), nor a `start` while you debug. A call
/// that moves the session becomes its driver; a `start`'s takes over once
/// the new session is under way (`None`); one that only reads leaves it be.
pub fn drive(store: &mut DebugStore, op: &str, driver: Driver, cx: &mut Context<DebugStore>) -> Result<Option<Driver>, String> {
    if store.driver().is_some_and(|driver| driver.taken) {
        if store.is_active() {
            return Err(TAKEN.to_owned());
        }
        store.set_driver(None, cx);
    }
    match claim(op, store.is_active(), store.driver().is_some())? {
        Claim::Start => return Ok(Some(driver)),
        Claim::Drive if store.is_active() => store.set_driver(Some(driver), cx),
        Claim::Drive | Claim::Read => {}
    }
    Ok(None)
}

/// Whether an agent drives the session that runs (and you didn't take it
/// over): the keys, the toolbar and the console leave it to the agent.
pub fn agent_drives(cx: &App) -> bool {
    store::read(cx).is_some_and(|store| store.is_active() && store.driver().is_some_and(|driver| !driver.taken))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn an_agent_reads_without_taking_the_session_and_never_ends_yours() {
        assert_eq!(claim("output", true, false), Ok(Claim::Read), "reading your paused session");
        assert_eq!(claim("stack", true, true), Ok(Claim::Read));
        assert_eq!(claim("start", true, false), Err(YOURS), "a session you started");
        assert_eq!(claim("start", true, true), Ok(Claim::Start), "its own, started again");
        assert_eq!(claim("start", false, false), Ok(Claim::Start));
        assert_eq!(claim("step_over", true, false), Ok(Claim::Drive));
    }
}
