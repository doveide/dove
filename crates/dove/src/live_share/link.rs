//! The bridge's way out: team payloads queued into the dove-share session.

use dove_agent::team::{bridge::Link, wire::TeamPayload};
use dove_share::{PeerId, Session};

use super::work::work_value;

pub(crate) struct ShareLink(pub Session);

impl Link for ShareLink {
    /// Queues `payload` (the session's `send` doesn't block); work goes on a
    /// stream of its own.
    fn send(&self, to: Option<&str>, payload: TeamPayload) {
        let to = to.map(PeerId::from);
        match &payload {
            TeamPayload::Work(state) => self.0.send_bulk(to.as_ref(), work_value(state)),
            _ => match serde_json::to_value(&payload) {
                Ok(value) => self.0.send(to.as_ref(), value),
                Err(err) => log::warn!("live share: can't encode a payload: {err}"),
            },
        }
    }
}
