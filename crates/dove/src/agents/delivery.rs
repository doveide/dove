//! Where a message sent while an agent worked stands, from what the session
//! did with it and what the agent's loop reported back:
//!
//! - queued: it waits in dove for the turn to end, then goes as the next
//!   prompt;
//! - steering: the loop has it and takes it when its step ends (the tool
//!   calls that run, or the reply being written);
//! - delivered: the loop put it into the conversation, which it says with
//!   the message's `Item::User`.
//!
//! A delivered message is kept until the agent goes on from it (its next
//! item, or the end of its turn), so the composer can show that it arrived.
//!
//! Pure: no GPUI.

use dove_agents::ItemId;

/// The state of a message sent while the agent worked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Waiting for the running turn to end.
    Queued,
    /// In the running turn's loop, waiting for its step to end.
    Steering,
    /// In the conversation: the model reads it with its next request.
    Delivered,
}

/// How a message goes to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// At once, as a prompt: the agent was idle, nothing waits.
    Prompt,
    /// As the next prompt, after waiting in the queue.
    Queue,
    /// Into the running turn.
    Steer,
}

/// A message handed to the agent after it waited, or to wait in its loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    /// Its user item in the transcript.
    pub item: ItemId,
    pub text: String,
    /// How many files went with it.
    pub attachments: usize,
    pub state: Delivery,
}

/// The messages handed to the agent that the composer still shows, oldest
/// first.
#[derive(Debug, Default)]
pub struct Deliveries {
    sent: Vec<Sent>,
}

impl Deliveries {
    pub fn list(&self) -> &[Sent] {
        &self.sent
    }

    /// The session sent a message by `route`; `item` shows it in the
    /// transcript. A prompt to an idle agent never waited: it isn't kept.
    pub fn sent(&mut self, route: Route, item: ItemId, text: &str, attachments: usize) {
        let state = match route {
            Route::Prompt => return,
            // Out of the queue, and queued still until the loop has it.
            Route::Queue => Delivery::Queued,
            Route::Steer => Delivery::Steering,
        };
        self.sent.push(Sent { item, text: text.to_owned(), attachments, state });
    }

    /// The loop put a user message saying `text` into the conversation: the
    /// oldest message still on its way that says so is delivered (the loop
    /// takes them in the order they were sent). Its transcript item, or
    /// `None` when no message on its way says `text`.
    pub fn delivered(&mut self, text: &str) -> Option<&ItemId> {
        let sent = self
            .sent
            .iter_mut()
            .find(|sent| sent.state != Delivery::Delivered && sent.text.trim_end() == text.trim_end())?;
        sent.state = Delivery::Delivered;
        Some(&sent.item)
    }

    /// The agent added an item of its own: it goes on from what was
    /// delivered, and the turn a prompt out of the queue started is under
    /// way (a flow may have reworded the prompt, so no echo matched it).
    /// Neither needs showing any more; a steer stays until the loop takes
    /// it. True when that dropped any.
    pub fn agent_went_on(&mut self) -> bool {
        self.retain(|sent| sent.state == Delivery::Steering)
    }

    /// Keep the messages `keep` says to (those whose transcript item is
    /// still there, after a rewind). True when any went.
    pub fn retain(&mut self, keep: impl FnMut(&Sent) -> bool) -> bool {
        let before = self.sent.len();
        self.sent.retain(keep);
        self.sent.len() != before
    }

    /// The session ended: nothing is on its way. True when any went.
    pub fn clear(&mut self) -> bool {
        self.retain(|_| false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(deliveries: &Deliveries) -> Vec<(&str, Delivery)> {
        deliveries.list().iter().map(|sent| (sent.text.as_str(), sent.state)).collect()
    }

    #[test]
    fn a_steer_is_steering_until_the_loop_takes_it_and_shown_until_the_agent_goes_on() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "use pnpm", 1);
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Steering)]);
        assert_eq!(deliveries.list()[0].attachments, 1);
        // The agent's items while its tool call runs change nothing.
        assert!(!deliveries.agent_went_on());
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Steering)]);
        // The loop echoes it (as sent, or with the line end trimmed).
        assert_eq!(deliveries.delivered("use pnpm\n").map(|item| &**item), Some("user-2"));
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Delivered)]);
        // The agent's next item: it is answering with it.
        assert!(deliveries.agent_went_on());
        assert!(deliveries.list().is_empty());
    }

    #[test]
    fn a_queued_prompt_stays_queued_until_the_loop_has_it() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Queue, "user-3".into(), "then the tests", 0);
        assert_eq!(states(&deliveries), [("then the tests", Delivery::Queued)]);
        assert!(deliveries.delivered("then the tests").is_some());
        assert_eq!(states(&deliveries), [("then the tests", Delivery::Delivered)]);
        assert!(deliveries.agent_went_on());
        // One the loop reworded (no echo says it) goes when its turn shows.
        deliveries.sent(Route::Queue, "user-4".into(), "and the docs", 0);
        assert!(deliveries.delivered("and the docs\n\nFrom the flow: …").is_none());
        assert!(deliveries.agent_went_on());
        assert!(deliveries.list().is_empty());
    }

    #[test]
    fn a_prompt_to_an_idle_agent_never_waited() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Prompt, "user-1".into(), "fix the gutter", 0);
        assert!(deliveries.list().is_empty());
        assert!(deliveries.delivered("fix the gutter").is_none());
    }

    #[test]
    fn the_loop_takes_steers_in_the_order_they_were_sent() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "stop", 0);
        deliveries.sent(Route::Steer, "user-3".into(), "use pnpm", 0);
        deliveries.sent(Route::Steer, "user-4".into(), "stop", 0);
        // Someone else's user message (mail from another agent) is no echo.
        assert!(deliveries.delivered("@Worker finished").is_none());
        assert_eq!(deliveries.delivered("stop").map(|item| &**item), Some("user-2"));
        assert_eq!(
            states(&deliveries),
            [("stop", Delivery::Delivered), ("use pnpm", Delivery::Steering), ("stop", Delivery::Steering)]
        );
        // The same words again are the later message.
        assert_eq!(deliveries.delivered("stop").map(|item| &**item), Some("user-4"));
        assert!(deliveries.agent_went_on());
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Steering)]);
    }

    #[test]
    fn a_rewind_or_the_sessions_end_drops_what_was_on_its_way() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "one", 0);
        deliveries.sent(Route::Steer, "user-3".into(), "two", 0);
        assert!(deliveries.retain(|sent| &*sent.item == "user-2"));
        assert_eq!(states(&deliveries), [("one", Delivery::Steering)]);
        assert!(!deliveries.retain(|_| true));
        assert!(deliveries.clear());
        assert!(!deliveries.clear());
    }
}
