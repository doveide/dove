//! One change set per task: everything an agent session changed and nobody
//! kept or undone yet. What is kept and undone lives in the change set (see
//! `agent`), so every view that offers Keep and Undo for a task (the
//! Changes view, the agents panel, the Agents board) asks here for the same
//! set, and a file kept in one is gone from all of them.

use std::collections::HashMap;

use gpui_kit::{App, AppContext as _, Entity, EntityId, Global};

use super::{ChangeSet, Span, Who};
use crate::agents::{AgentSession, AgentStore};

#[derive(Default)]
struct SessionChanges(HashMap<EntityId, Entity<ChangeSet>>);

impl Global for SessionChanges {}

/// `session`'s pending change: every edit of everyone in it, followed live.
/// Made the first time it is asked for; sets of sessions that closed are
/// dropped then.
pub fn of_session(session: &Entity<AgentSession>, cx: &mut App) -> Entity<ChangeSet> {
    let id = session.entity_id();
    if let Some(set) = cx.try_global::<SessionChanges>().and_then(|sets| sets.0.get(&id)) {
        return set.clone();
    }
    let open: Vec<EntityId> = AgentStore::read_global(cx).sessions().iter().map(|session| session.entity_id()).collect();
    let session = session.clone();
    let set = cx.new(|cx| ChangeSet::agent(session, Who::Everyone, Span::Session, cx));
    let sets = &mut cx.default_global::<SessionChanges>().0;
    sets.retain(|id, _| open.contains(id));
    sets.insert(id, set.clone());
    set
}

/// `session`'s pending change if anything asked for it already.
pub fn existing(session: &Entity<AgentSession>, cx: &App) -> Option<Entity<ChangeSet>> {
    cx.try_global::<SessionChanges>().and_then(|sets| sets.0.get(&session.entity_id()).cloned())
}
