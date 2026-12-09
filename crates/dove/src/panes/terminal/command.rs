//! One command of an agent's `bash` tool in a terminal tab ("Open in
//! Terminal →" under a running command in the chat): the command line,
//! what it printed so far and what follows, read off its transcript item
//! as the session streams it. A command reads no input: the tab is
//! watched, and Stop stops it alone (the agent goes on).

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, SystemTime},
};

use dove_agent::tools::service::FeedStatus;
use dove_agents::{Command, Item, ItemId, ToolCall, ToolStatus};
use dove_terminal::{StreamEvent, StreamLink, TerminalView};
use gpui_kit::*;

use super::{TerminalPanel, command_line, crlf, style};
use crate::{agents::AgentSession, panes::home_relative, theme::tokens};

/// How much of what was sent is kept to find where it ended in output
/// whose start was cut off.
const ANCHOR: usize = 256;

/// The command an agent's terminal tab shows.
#[derive(Clone)]
pub(crate) struct CommandFeed {
    /// The task's session, which takes the Stop.
    lead: Entity<AgentSession>,
    /// The agent that runs it (a Flock worker's name); `None`: the task's own.
    agent: Option<Arc<str>>,
    /// The transcript holding its item.
    source: Entity<AgentSession>,
    item: ItemId,
    command: String,
    cwd: PathBuf,
}

impl CommandFeed {
    /// Command item `item` of `source`'s transcript, run by `agent` of task
    /// `lead`; `None` when there is no such command.
    pub(crate) fn new(
        lead: Entity<AgentSession>,
        agent: Option<Arc<str>>,
        source: Entity<AgentSession>,
        item: ItemId,
        cx: &App,
    ) -> Option<Self> {
        let session = source.read(cx);
        let call = find(session.items(), &item)?;
        let command = call.title.strip_prefix("$ ")?.lines().next().unwrap_or_default().trim().to_string();
        let cwd = session.cwd().to_path_buf();
        Some(Self { lead, agent, source, item, command, cwd })
    }

    /// Whether it is `other`'s command: the same item of the same
    /// transcript (item ids are counted per agent, so every task and every
    /// worker has a `dove-tool-4`).
    pub(crate) fn same_command(&self, other: &CommandFeed) -> bool {
        self.source == other.source && self.item == other.item
    }

    pub(crate) fn session(&self) -> &Entity<AgentSession> {
        &self.lead
    }

    /// The agent that runs it: a Flock worker's name; `None`: the task's
    /// own (its lead).
    pub(crate) fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The tab's name: the command, cut short.
    pub(crate) fn label(&self) -> SharedString {
        let mut label: String = self.command.chars().take(32).collect();
        if label.len() < self.command.len() {
            label.push('…');
        }
        label.into()
    }

    /// Where the command is, as a service's terminal says it.
    pub(crate) fn status(&self, cx: &App) -> FeedStatus {
        let session = self.source.read(cx);
        let ix = session.items().iter().position(|item| matches!(item, Item::Tool(call) if call.id == self.item));
        let Some(call) = ix.and_then(|ix| match &session.items()[ix] {
            Item::Tool(call) => Some(call),
            _ => None,
        }) else {
            return FeedStatus::Stopped { after: Duration::ZERO };
        };
        let after = call.duration.unwrap_or_default();
        match call.status {
            ToolStatus::Pending | ToolStatus::Running => {
                let started = ix.and_then(|ix| session.times().get(ix).copied());
                FeedStatus::Running { up: started.and_then(|started| SystemTime::now().duration_since(started).ok()).unwrap_or_default() }
            }
            ToolStatus::Done => FeedStatus::Exited { code: Some(0), after },
            ToolStatus::Failed if stopped(&call.output) => FeedStatus::Stopped { after },
            ToolStatus::Failed => FeedStatus::Exited { code: exit_code(&call.output), after },
        }
    }

    /// Stop it: it alone is killed, its agent reads that you stopped it.
    pub(crate) fn stop(&self, cx: &mut App) {
        let (agent, item) = (self.agent.clone(), self.item.clone());
        self.lead.update(cx, |session, cx| {
            session.command(Command::StopCall { agent, item }, cx);
        });
    }
}

/// The view of `feed`, fed as its item grows; the subscription keeps it
/// fed.
pub(super) fn view(feed: &CommandFeed, cx: &mut Context<TerminalPanel>) -> (Result<Entity<TerminalView>, SharedString>, Subscription) {
    let (sender, events) = mpsc::channel();
    let mut first = command_line(&home_relative(&feed.cwd), &feed.command, tokens(cx).text_muted).into_bytes();
    let mut sent = Sent::default();
    let mut after_cr = false;
    let mut ended = false;
    if let Some(call) = find(feed.source.read(cx).items(), &feed.item) {
        if call.status == ToolStatus::Running || call.status == ToolStatus::Pending {
            first.extend(crlf(call.output.as_bytes(), &mut after_cr));
            sent.update(&call.output);
        } else {
            // Ended before the tab opened: what it returned, then its end.
            first.extend(crlf(call.output.as_bytes(), &mut after_cr));
            ended = true;
        }
    }
    let _ = sender.send(StreamEvent::Replay(first));
    if ended {
        let _ = sender.send(StreamEvent::Exited(exit_of(&feed.status(cx))));
    }
    let view =
        TerminalView::attach_stream(Arc::new(Watched), events.into_iter(), (120, 24), feed.label(), Some(feed.cwd.clone()), style(cx), cx)
            .map_err(|err| SharedString::from(format!("{err:#}")));
    if let Ok(view) = &view {
        view.update(cx, |view, _| view.set_read_only(true));
    }
    let watched = feed.clone();
    let subscription = cx.observe(&feed.source, move |_, source, cx| {
        if ended {
            return;
        }
        let Some(call) = find(source.read(cx).items(), &watched.item) else { return };
        if matches!(call.status, ToolStatus::Pending | ToolStatus::Running) {
            let new = &call.output[sent.start(&call.output)..];
            if !new.is_empty() {
                let _ = sender.send(StreamEvent::Output(crlf(new.as_bytes(), &mut after_cr)));
            }
            sent.update(&call.output);
            return;
        }
        // Its result replaces what streamed: only its end is news.
        ended = true;
        let _ = sender.send(StreamEvent::Exited(exit_of(&watched.status(cx))));
        cx.notify();
    });
    (view, subscription)
}

fn find<'a>(items: &'a [Item], id: &ItemId) -> Option<&'a ToolCall> {
    items.iter().rev().find_map(|item| match item {
        Item::Tool(call) if &call.id == id => Some(call),
        _ => None,
    })
}

/// The code a terminal says a run ended with.
fn exit_of(status: &FeedStatus) -> i32 {
    match status {
        FeedStatus::Exited { code, .. } => code.unwrap_or(-1),
        FeedStatus::Running { .. } | FeedStatus::Stopped { .. } => -1,
    }
}

/// The user stopped it (or the turn it ran in).
fn stopped(output: &str) -> bool {
    let output = output.trim_start();
    output.starts_with("Interrupted: the user stopped") || output.starts_with("Not run: the user stopped")
}

/// "Exit code 101." at the end of a command's result.
fn exit_code(output: &str) -> Option<i32> {
    output.lines().rev().find_map(|line| line.trim().strip_prefix("Exit code ")?.strip_suffix('.')?.parse().ok())
}

/// How much of the output was sent: its length then, and its end, to find
/// where it stopped once the output's start is cut off (a long output
/// keeps its tail).
#[derive(Default)]
struct Sent {
    len: usize,
    tail: String,
}

impl Sent {
    /// Where the output not sent yet starts in `now`.
    fn start(&self, now: &str) -> usize {
        if self.len <= now.len() && now.get(self.len - self.tail.len()..self.len) == Some(self.tail.as_str()) {
            return self.len;
        }
        match now.find(self.tail.as_str()) {
            Some(at) if !self.tail.is_empty() => at + self.tail.len(),
            _ => 0,
        }
    }

    fn update(&mut self, now: &str) {
        let mut from = now.len().saturating_sub(ANCHOR);
        while !now.is_char_boundary(from) {
            from += 1;
        }
        self.len = now.len();
        self.tail = now[from..].to_string();
    }
}

/// Typing into a command's tab goes nowhere: it reads no input.
struct Watched;

impl StreamLink for Watched {
    fn write(&self, _: &[u8]) {}

    fn resize(&self, _: u16, _: u16) {}
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn what_follows_is_sent_once_even_when_the_start_is_cut_off() {
        let mut sent = Sent::default();
        assert_eq!(sent.start("abc"), 0);
        sent.update("abc");
        assert_eq!(&"abcdef"[sent.start("abcdef")..], "def");
        let long = format!("{}end", "x".repeat(400));
        sent.update(&long);
        // The output grew past its limit and lost its start.
        let cut = format!("{}more", &long[100..]);
        assert_eq!(&cut[sent.start(&cut)..], "more");
        // Nothing of it is left: all of it is news.
        assert_eq!(sent.start("xyz"), 0);
    }

    #[test]
    fn a_stopped_or_failed_command_reads_as_such() {
        assert!(stopped("Interrupted: the user stopped this command while it was running"));
        assert!(!stopped("boom\nExit code 3."));
        assert_eq!(exit_code("boom\n\nExit code 101."), Some(101));
        assert_eq!(exit_code("[Cancelled]"), None);
    }

    #[test]
    fn a_command_is_its_transcripts_not_every_one_with_its_item_id() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let (task_a, task_b) = (cx.new(|_| crate::agents::tests::session()), cx.new(|_| crate::agents::tests::session()));
            let feed = |source: &Entity<AgentSession>, item: &str| CommandFeed {
                lead: source.clone(),
                agent: None,
                source: source.clone(),
                item: item.into(),
                command: "seq 1 5000".into(),
                cwd: PathBuf::from("."),
            };
            assert!(feed(&task_a, "dove-tool-4").same_command(&feed(&task_a, "dove-tool-4")));
            // Another task's (or worker's) `dove-tool-4` is another command.
            assert!(!feed(&task_a, "dove-tool-4").same_command(&feed(&task_b, "dove-tool-4")));
            assert!(!feed(&task_a, "dove-tool-4").same_command(&feed(&task_a, "dove-tool-5")));
        });
    }
}
