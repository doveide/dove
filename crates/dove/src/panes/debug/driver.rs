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

/// The chat of the agent driving the session (its watch tab, a worker's).
pub fn open_chat(who: &Who, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    let (session, worker) = (who.session.clone(), who.worker.clone());
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| match worker {
            Some(worker) => workspace.open_watch_on(session, Some(worker), window, cx),
            None => workspace.open_session(session, window, cx),
        });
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

/// Whether the agent's `op` may run on the store's session: no once you
/// took it over (while it runs). Else the call becomes its driver; a
/// `start`'s takes over once the new session is under way (`None`).
pub fn drive(store: &mut DebugStore, op: &str, driver: Driver, cx: &mut Context<DebugStore>) -> Result<Option<Driver>, String> {
    if store.driver().is_some_and(|driver| driver.taken) {
        if store.is_active() {
            return Err(TAKEN.to_owned());
        }
        store.set_driver(None, cx);
    }
    if op == "start" {
        return Ok(Some(driver));
    }
    if store.is_active() {
        store.set_driver(Some(driver), cx);
    }
    Ok(None)
}
