//! Who may message whom in a flow (flow-design.md §3.5). The bus asks
//! [`TalkPolicy::allows`] when it resolves a message's recipients; the user,
//! writing as the lead, is never filtered. Owned by the agents-on-flows slice.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use super::NodePath;

/// How two seats of a run are related on the bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kin {
    /// The recipient started the sender, or the sender started it.
    ParentOrChild,
    Other,
}

/// Can-talk wires, by node (a Swarm end stands for its inner entry agent).
/// Copies of one node may talk to each other only through a can-talk loop on
/// that node.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TalkPolicy {
    pub pairs: HashSet<(NodePath, NodePath)>,
    /// The wire (`scope/wire`) of each pair, both ways round: a message
    /// between them pulses it in the live view.
    pub wires: HashMap<(NodePath, NodePath), Arc<str>>,
    /// How many questions an agent of the first node may ask one of the
    /// second in a run: the can-talk wire's "at most" (both ways round
    /// when it says so).
    pub asks: HashMap<(NodePath, NodePath), u32>,
}

impl TalkPolicy {
    /// Whether an agent of node `from` may address one of node `to`
    /// (`None`: a seat with no node, the conductor or the entry agent).
    pub fn allows(&self, from: Option<&NodePath>, to: Option<&NodePath>, kin: Kin) -> bool {
        if kin == Kin::ParentOrChild {
            return true;
        }
        let (Some(from), Some(to)) = (from, to) else { return false };
        self.pairs.contains(&(from.clone(), to.clone())) || self.pairs.contains(&(to.clone(), from.clone()))
    }

    /// The can-talk wire between `from` and `to`, if one joins them.
    pub fn wire(&self, from: Option<&NodePath>, to: Option<&NodePath>) -> Option<Arc<str>> {
        self.wires.get(&(from?.clone(), to?.clone())).cloned()
    }

    /// How many questions `from` may ask `to` in a run, when a can-talk
    /// wire with a limit joins them that way round.
    pub fn ask_limit(&self, from: &NodePath, to: &NodePath) -> Option<u32> {
        self.asks.get(&(from.clone(), to.clone())).copied()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn parents_and_children_always_talk_others_only_over_a_wire() {
        let (a, b, c): (NodePath, NodePath, NodePath) = ("a".into(), "b".into(), "c".into());
        let mut policy = TalkPolicy::default();
        policy.pairs.insert((a.clone(), b.clone()));
        policy.pairs.insert((c.clone(), c.clone()));
        assert!(policy.allows(Some(&a), Some(&c), Kin::ParentOrChild));
        assert!(policy.allows(None, Some(&a), Kin::ParentOrChild));
        assert!(policy.allows(Some(&a), Some(&b), Kin::Other) && policy.allows(Some(&b), Some(&a), Kin::Other), "undirected");
        assert!(!policy.allows(Some(&a), Some(&c), Kin::Other));
        assert!(!policy.allows(Some(&a), Some(&a), Kin::Other), "copies of a node talk only through a loop on it");
        assert!(policy.allows(Some(&c), Some(&c), Kin::Other));
        assert!(!policy.allows(None, Some(&a), Kin::Other));
    }
}
