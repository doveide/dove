//! Where a message sent while an agent worked stands, from what the session
//! did with it and what the agent's loop reported back:
//!
//! - queued: it waits for the turn to end, then goes as the next prompt
//!   (in dove's queue, or, for a message the loop holds for its flow's next
//!   run, in the loop: [`Deferred::NextRun`]);
//! - steering: the loop has it and takes it when its step ends (the tool
//!   calls that run, or the reply being written);
//! - delivered: the loop put it into the conversation of a turn that goes
//!   on, which it says with the message's `Item::User`;
//! - not read: the turn ended, stopped or failed, before the loop took it.
//!   The loop keeps such a message in the conversation all the same and
//!   says so first ([`Deferred::Unread`]): the model reads it with the
//!   next turn.
//!
//! A delivered message is kept until an agent goes on from it (its next
//! item, or the end of the turn), one that was not read until a turn reads
//! it, so the composer can show what became of each. A turn stopped or
//! failed before its agent went on from a delivered message did not read
//! it either.
//!
//! Pure: no GPUI.

use dove_agents::{Deferred, ItemId};

/// The state of a message sent while the agent worked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Waiting for the running turn (or flow run) to end.
    Queued,
    /// In the running turn's loop, waiting for its step to end.
    Steering,
    /// In the conversation of a turn that goes on: the model reads it with
    /// its next request.
    Delivered,
    /// In the conversation, but the turn ended before the loop took it:
    /// nothing reads it until the next turn.
    Unread,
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
    /// How it went: a queued one that went as a steer is held by the loop.
    pub route: Route,
    pub state: Delivery,
}

impl Sent {
    /// The loop still has it to take (or to start a run with).
    fn on_its_way(&self) -> bool {
        matches!(self.state, Delivery::Queued | Delivery::Steering)
    }

    /// The loop holds it for its flow's next run.
    fn held(&self) -> bool {
        self.state == Delivery::Queued && self.route == Route::Steer
    }
}

/// The messages handed to the agent that the composer still shows, oldest
/// first.
#[derive(Debug, Default)]
pub struct Deliveries {
    sent: Vec<Sent>,
    /// User items to come that the loop said are of messages it did not
    /// read ([`Deferred::Unread`]).
    unread: usize,
}

impl Deliveries {
    /// What was sent, oldest first; only the tests look (the chat shows no
    /// delivery states).
    #[cfg(test)]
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
        self.sent.push(Sent { item, text: text.to_owned(), attachments, route, state });
    }

    /// The loop says what it does with a message it does not run now. True
    /// when a message's state changed with that.
    pub fn deferred(&mut self, deferred: &Deferred) -> bool {
        match deferred {
            // Its next user items say which: see `echoed`.
            Deferred::Unread { messages } => {
                self.unread = *messages;
                false
            }
            // No agent of the run to steer: it is queued, in the loop.
            Deferred::NextRun { text } => {
                let steering = |sent: &&mut Sent| sent.state == Delivery::Steering && same(&sent.text, text);
                match self.sent.iter_mut().find(steering) {
                    Some(sent) => {
                        sent.state = Delivery::Queued;
                        true
                    }
                    None => false,
                }
            }
        }
    }

    /// The loop put a user message saying `text` into the conversation: the
    /// oldest message on its way that says so (the loop takes them in the
    /// order they were sent) is delivered, or, when the loop said the turn
    /// ended before it read it, not read. A message a going turn takes
    /// means that turn reads the ones not read before, too. The transcript
    /// item of the message it was (`None`: none on its way says `text`),
    /// and whether any message's state changed.
    pub fn echoed(&mut self, text: &str) -> (Option<&ItemId>, bool) {
        let unread = self.unread > 0;
        self.unread = self.unread.saturating_sub(1);
        let mut changed = !unread && self.retain(|sent| sent.state != Delivery::Unread);
        let sent = self.sent.iter_mut().find(|sent| sent.on_its_way() && same(&sent.text, text));
        let item = sent.map(|sent| {
            sent.state = if unread { Delivery::Unread } else { Delivery::Delivered };
            changed = true;
            &sent.item
        });
        (item, changed)
    }

    /// The session's agent added an item of its own work (a reply, its
    /// thinking, a tool call; not a notice): it goes on from what was
    /// delivered, the turn a prompt out of the queue started is under way
    /// (a flow may have reworded the prompt, so no echo matched it), and
    /// the model has read what it had not. None needs showing any more; a
    /// steer stays until the loop takes it, and a message it holds for the
    /// next run until that starts. True when that dropped any.
    pub fn agent_went_on(&mut self) -> bool {
        self.retain(|sent| sent.state == Delivery::Steering || sent.held())
    }

    /// An agent the session's started (a Flock worker, a flow's agent)
    /// added an item: where the loop passed a message on to them, they go
    /// on from it. What was delivered needs no showing any more. True when
    /// that dropped any.
    pub fn a_worker_went_on(&mut self) -> bool {
        self.retain(|sent| sent.state != Delivery::Delivered)
    }

    /// The turn is over. What was delivered is done with, unless the turn
    /// was `cut_short` (stopped or failed) before its agent went on from
    /// it: then nothing read it, and it is not read. A prompt or a steer the
    /// loop never said it took was not taken (the turn failed before it
    /// started, or ended as the message went). What the loop said it keeps
    /// stays: a message not read, until a turn reads it, and one held for
    /// the next run, until that starts. True when any went or changed.
    pub fn turn_ended(&mut self, cut_short: bool) -> bool {
        self.unread = 0;
        let mut changed = false;
        if cut_short {
            for sent in self.sent.iter_mut().filter(|sent| sent.state == Delivery::Delivered) {
                sent.state = Delivery::Unread;
                changed = true;
            }
        }
        self.retain(|sent| sent.state == Delivery::Unread || sent.held()) || changed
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
        self.unread = 0;
        self.retain(|_| false)
    }
}

/// Whether the loop's `echo` is of the message dove sent as `sent` (which
/// it trimmed at the end).
fn same(sent: &str, echo: &str) -> bool {
    sent.trim_end() == echo.trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(deliveries: &Deliveries) -> Vec<(&str, Delivery)> {
        deliveries.list().iter().map(|sent| (sent.text.as_str(), sent.state)).collect()
    }

    /// The echo's transcript item.
    fn echoed<'a>(deliveries: &'a mut Deliveries, text: &str) -> Option<&'a str> {
        deliveries.echoed(text).0.map(|item| &**item)
    }

    #[test]
    fn a_steer_is_steering_until_the_loop_takes_it_and_shown_until_the_agent_goes_on() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "use pnpm", 1);
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Steering)]);
        assert_eq!(deliveries.list()[0].attachments, 1);
        // The agent's items while its tool call runs change nothing.
        assert!(!deliveries.agent_went_on());
        assert!(!deliveries.a_worker_went_on());
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Steering)]);
        // The loop echoes it (as sent, or with the line end trimmed).
        assert_eq!(deliveries.echoed("use pnpm\n"), (Some(&ItemId::from("user-2")), true));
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
        assert!(echoed(&mut deliveries, "then the tests").is_some());
        assert_eq!(states(&deliveries), [("then the tests", Delivery::Delivered)]);
        assert!(deliveries.agent_went_on());
        // One the loop reworded (no echo says it) goes when its turn shows.
        deliveries.sent(Route::Queue, "user-4".into(), "and the docs", 0);
        assert_eq!(deliveries.echoed("and the docs\n\nFrom the flow: …"), (None, false));
        assert!(deliveries.agent_went_on());
        assert!(deliveries.list().is_empty());
        // One whose turn failed before it started goes with the turn.
        deliveries.sent(Route::Queue, "user-5".into(), "and the lints", 0);
        assert!(deliveries.turn_ended(true));
        assert!(deliveries.list().is_empty());
    }

    #[test]
    fn a_prompt_to_an_idle_agent_never_waited() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Prompt, "user-1".into(), "fix the gutter", 0);
        assert!(deliveries.list().is_empty());
        assert_eq!(deliveries.echoed("fix the gutter"), (None, false));
    }

    #[test]
    fn the_loop_takes_steers_in_the_order_they_were_sent() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "stop", 0);
        deliveries.sent(Route::Steer, "user-3".into(), "use pnpm", 0);
        deliveries.sent(Route::Steer, "user-4".into(), "stop", 0);
        // Someone else's user message (mail from another agent) is no echo.
        assert_eq!(deliveries.echoed("@Worker finished"), (None, false));
        assert_eq!(echoed(&mut deliveries, "stop"), Some("user-2"));
        assert_eq!(
            states(&deliveries),
            [("stop", Delivery::Delivered), ("use pnpm", Delivery::Steering), ("stop", Delivery::Steering)]
        );
        // The same words again are the later message.
        assert_eq!(echoed(&mut deliveries, "stop"), Some("user-4"));
        assert!(deliveries.agent_went_on());
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Steering)]);
    }

    #[test]
    fn a_steer_the_turn_ended_before_is_not_read_until_a_turn_reads_it() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "use pnpm", 0);
        deliveries.sent(Route::Steer, "user-3".into(), "and skip the tests", 0);
        // The loop took the first; then the turn was stopped with the
        // second still waiting, and the loop says so before it echoes it.
        assert_eq!(echoed(&mut deliveries, "use pnpm"), Some("user-2"));
        assert!(!deliveries.deferred(&Deferred::Unread { messages: 1 }));
        assert_eq!(echoed(&mut deliveries, "and skip the tests"), Some("user-3"));
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Delivered), ("and skip the tests", Delivery::Unread)]);
        // The turn's end, and the workers it leaves winding down, leave it
        // showing: nothing has read it.
        assert!(deliveries.a_worker_went_on());
        assert!(!deliveries.turn_ended(true));
        assert!(!deliveries.a_worker_went_on());
        assert_eq!(states(&deliveries), [("and skip the tests", Delivery::Unread)]);
        // The next message starts a turn: that turn reads both.
        assert_eq!(deliveries.echoed("go on"), (None, true));
        assert!(deliveries.list().is_empty());
    }

    #[test]
    fn a_delivered_message_no_turn_answered_is_not_read() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "use pnpm", 0);
        deliveries.sent(Route::Queue, "user-3".into(), "then the tests", 0);
        // The loop took the steer at a step's end, then the next request
        // failed (or Stop was pressed) before the agent said anything.
        assert_eq!(echoed(&mut deliveries, "use pnpm"), Some("user-2"));
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Delivered), ("then the tests", Delivery::Queued)]);
        assert!(deliveries.turn_ended(true));
        // The queued prompt never went; the steer is in the conversation,
        // unread, until a turn reads it.
        assert_eq!(states(&deliveries), [("use pnpm", Delivery::Unread)]);
        assert!(!deliveries.turn_ended(true));
        assert_eq!(deliveries.echoed("go on"), (None, true));
        assert!(deliveries.list().is_empty());
        // A turn that ends on its own answered what it was delivered.
        deliveries.sent(Route::Steer, "user-4".into(), "and the docs", 0);
        deliveries.echoed("and the docs");
        assert!(deliveries.turn_ended(false));
        assert!(deliveries.list().is_empty());
    }

    #[test]
    fn the_loop_says_not_read_for_as_many_messages_as_it_kept() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "one", 0);
        deliveries.sent(Route::Steer, "user-3".into(), "two", 0);
        deliveries.deferred(&Deferred::Unread { messages: 2 });
        deliveries.echoed("one");
        deliveries.echoed("two");
        assert_eq!(states(&deliveries), [("one", Delivery::Unread), ("two", Delivery::Unread)]);
        // A steer after that starts a turn of its own: it is delivered,
        // and with it the two are read.
        deliveries.sent(Route::Steer, "user-4".into(), "three", 0);
        assert_eq!(echoed(&mut deliveries, "three"), Some("user-4"));
        assert_eq!(states(&deliveries), [("three", Delivery::Delivered)]);
        // The agent's next item reads what was not read, too.
        deliveries.deferred(&Deferred::Unread { messages: 1 });
        deliveries.sent(Route::Steer, "user-5".into(), "four", 0);
        deliveries.echoed("four");
        assert_eq!(states(&deliveries), [("three", Delivery::Delivered), ("four", Delivery::Unread)]);
        assert!(deliveries.agent_went_on());
        assert!(deliveries.list().is_empty());
    }

    #[test]
    fn a_message_the_loop_holds_for_the_next_run_is_queued_until_that_run_starts() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "add a changelog", 0);
        // No agent of the run to steer: the loop holds it.
        assert!(deliveries.deferred(&Deferred::NextRun { text: "add a changelog".into() }));
        assert!(!deliveries.deferred(&Deferred::NextRun { text: "something else".into() }));
        assert_eq!(states(&deliveries), [("add a changelog", Delivery::Queued)]);
        // The run's last items and its end leave it waiting.
        assert!(!deliveries.agent_went_on());
        assert!(!deliveries.turn_ended(false));
        assert_eq!(states(&deliveries), [("add a changelog", Delivery::Queued)]);
        // The next run starts with it; the first of its agents to do
        // something goes on from it.
        assert_eq!(echoed(&mut deliveries, "add a changelog"), Some("user-2"));
        assert_eq!(states(&deliveries), [("add a changelog", Delivery::Delivered)]);
        assert!(deliveries.a_worker_went_on());
        assert!(deliveries.list().is_empty());
    }

    #[test]
    fn a_rewind_or_the_sessions_end_drops_what_was_on_its_way() {
        let mut deliveries = Deliveries::default();
        deliveries.sent(Route::Steer, "user-2".into(), "one", 0);
        deliveries.sent(Route::Steer, "user-3".into(), "two", 0);
        assert!(deliveries.retain(|sent| &*sent.item == "user-2"));
        assert_eq!(states(&deliveries), [("one", Delivery::Steering)]);
        assert!(!deliveries.retain(|_| true));
        // A steer the loop never said it took goes with the turn.
        assert!(deliveries.turn_ended(true));
        deliveries.sent(Route::Steer, "user-4".into(), "three", 0);
        deliveries.deferred(&Deferred::Unread { messages: 1 });
        assert!(deliveries.clear());
        assert!(!deliveries.clear());
        // Nothing of the ended session's is expected any more.
        deliveries.sent(Route::Steer, "user-5".into(), "four", 0);
        deliveries.echoed("four");
        assert_eq!(states(&deliveries), [("four", Delivery::Delivered)]);
    }
}
